// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Behavioural tests for `scripts/gate.sh`, the integrate-gate runner.
//!
//! Every test builds a throwaway git repository under `target/tmp`, links
//! the real script into it, and runs the script there with stub `cargo` and
//! `rustc` executables first on a hermetic `PATH`. The stubs record their
//! argv and behave as the files beside them say, so a test can pin exactly
//! which commands the gate runs, in which order, and how each exit status,
//! missing tool, lock conflict and signal is reported. Nothing here builds,
//! lints or tests the real workspace.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::OnceLock;
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime};

use nask_api::vocabulary::{VocabularyFinding, scan_text};

/// Every gate step, in the order the script runs them.
const STEPS: [&str; 7] = ["fmt", "clippy", "test", "doc", "placement", "audit", "deny"];

/// The only system utilities visible on a sandbox `PATH`. A new dependency
/// of the script on any other tool fails these tests instead of failing on
/// a machine that lacks it.
const SYSTEM_TOOLS: &[&str] = &[
    "awk", "bash", "cat", "date", "env", "find", "flock", "git", "grep", "head", "ln", "mkdir",
    "mv", "rm", "sed", "sleep", "sort", "tail", "wc",
];

/// The pinned channel every fixture repository declares.
const CHANNEL: &str = "9.9.9";

/// Test double for `cargo` and `rustc`. Behaviour comes from files that sit
/// beside the path the stub was invoked as: `probe-rc.<key>` (version probe
/// exit status), `version.<key>`, `rc.<key>` (step exit status), `out.<key>`
/// and `err.<key>` (canned output), `hold.<key>` (block until `release`
/// exists) and `stdin.<key>` (capture whatever stdin carries).
const STUB_SCRIPT: &str = r#"#!/bin/sh
dir=${0%/*}
tool=${0##*/}
first=${1-}
key=$tool
case $first in
  fmt | clippy | audit | deny | test | doc) key=$first ;;
  xtask) key=${2-xtask} ;;
esac
probe=0
case " $* " in
  *" --version "*) probe=1 ;;
esac
{
  printf '%s %s' "$tool" "$*"
  if [ -n "${RUSTDOCFLAGS+set}" ]; then printf ' [RUSTDOCFLAGS=%s]' "$RUSTDOCFLAGS"; fi
  printf '\n'
} >>"$dir/calls.log"
if [ "$probe" = 1 ]; then
  rc=0
  if [ -f "$dir/probe-rc.$key" ]; then rc=$(cat "$dir/probe-rc.$key"); fi
  if [ "$rc" = 0 ]; then
    ver=9.9.9
    if [ -f "$dir/version.$key" ]; then ver=$(cat "$dir/version.$key"); fi
    case $key in
      fmt) name=rustfmt ;;
      audit) name=cargo-audit ;;
      deny) name=cargo-deny ;;
      *) name=$key ;;
    esac
    echo "$name $ver (stub)"
  else
    echo "error: $key is not available in this stub" >&2
  fi
  exit "$rc"
fi
: >"$dir/started.$key"
echo $$ >"$dir/pid.$key"
if [ -f "$dir/stdin.$key" ]; then cat >"$dir/stdin-data.$key"; fi
if [ -f "$dir/out.$key" ]; then cat "$dir/out.$key"; else echo "stub $key ran"; fi
if [ -f "$dir/err.$key" ]; then cat "$dir/err.$key" >&2; fi
while [ -f "$dir/hold.$key" ] && [ ! -f "$dir/release" ]; do sleep 0.05; done
rc=0
if [ -f "$dir/rc.$key" ]; then rc=$(cat "$dir/rc.$key"); fi
: >"$dir/finished.$key"
exit "$rc"
"#;

/// The script under test.
fn real_script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/gate.sh")
}

/// The stub, written once per machine and published by rename so no test
/// ever execs a file that is still open for writing.
fn shared_stub() -> &'static Path {
    static STUB: OnceLock<PathBuf> = OnceLock::new();
    STUB.get_or_init(|| {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("gate-stub");
        fs::create_dir_all(&dir).expect("create the stub directory");
        let path = dir.join("stub");
        if fs::read_to_string(&path).ok().as_deref() != Some(STUB_SCRIPT) {
            let scratch = dir.join(format!("stub.{}", std::process::id()));
            fs::write(&scratch, STUB_SCRIPT).expect("write the stub");
            fs::set_permissions(&scratch, fs::Permissions::from_mode(0o755))
                .expect("make the stub executable");
            fs::rename(&scratch, &path).expect("publish the stub");
        }
        path
    })
}

/// Link the stub into `dir` as `cargo` and `rustc`.
fn install_stub_tools(dir: &Path) {
    for tool in ["cargo", "rustc", "node"] {
        symlink(shared_stub(), dir.join(tool)).expect("link a stub tool");
    }
}

/// Create a fake pinned toolchain under `rustup_home`; returns its bin.
fn install_toolchain(rustup_home: &Path) -> PathBuf {
    let bin = rustup_home.join(format!("toolchains/{CHANNEL}-fake-host/bin"));
    fs::create_dir_all(&bin).expect("create the toolchain bin");
    install_stub_tools(&bin);
    bin
}

/// Find `tool` on the test process's own `PATH`.
fn which(tool: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(tool))
        .find(|candidate| candidate.is_file())
}

/// Write one stub behaviour file into `dir`.
fn write_config(dir: &Path, file: &str, contents: &str) {
    fs::write(dir.join(file), contents).expect("write a stub config file");
}

/// The recorded stub invocations under `dir`, oldest first.
fn read_calls(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join("calls.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Retry a spawn that hits a transient "text file busy" (ETXTBSY) exec.
fn retry_busy<T>(mut attempt: impl FnMut() -> std::io::Result<T>) -> T {
    let mut tries = 0;
    loop {
        tries += 1;
        match attempt() {
            Ok(value) => return value,
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 5 => {
                sleep(Duration::from_millis(25 * tries));
            }
            Err(error) => panic!("could not start the process: {error}"),
        }
    }
}

/// Exit status and captured streams of one gate invocation.
struct Run {
    code: i32,
    out: String,
    err: String,
}

impl Run {
    fn from_output(output: &Output) -> Self {
        Self {
            code: output.status.code().unwrap_or(-1),
            out: String::from_utf8_lossy(&output.stdout).into_owned(),
            err: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    /// Everything a failed assertion needs to show.
    fn report(&self) -> String {
        format!(
            "exit {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            self.code, self.out, self.err
        )
    }
}

/// A gate run started in the background; the stub `hold.*` files keep its
/// step blocked until `release` is called.
struct Background {
    child: Option<Child>,
    release: PathBuf,
}

impl Background {
    fn pid(&self) -> u32 {
        self.child.as_ref().expect("child is running").id()
    }

    fn release(&self) {
        fs::write(&self.release, "").expect("write the release marker");
    }

    /// Wait for the run to end and return what it printed.
    fn finish(mut self) -> Run {
        let child = self.child.take().expect("child is running");
        let output = child.wait_with_output().expect("wait for the gate");
        Run::from_output(&output)
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        let _ = fs::write(&self.release, "");
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Deliver `signal` (a name such as `TERM`) to `pid`.
fn send_signal(signal: &str, pid: u32) {
    let status = Command::new("sh")
        .args(["-c", &format!("kill -{signal} {pid}")])
        .status()
        .expect("run kill");
    assert!(status.success(), "kill -{signal} {pid} failed");
}

/// True when this process inherited SIGINT as ignored (a background job of
/// a non-interactive shell); no child of ours can trap it then.
fn sigint_is_ignored() -> bool {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status.lines().find_map(|line| {
                line.strip_prefix("SigIgn:")
                    .map(|mask| mask.trim().to_owned())
            })
        })
        .and_then(|mask| u64::from_str_radix(&mask, 16).ok())
        .is_some_and(|mask| mask & 0b10 != 0)
}

/// A throwaway repository plus the tool directories one test runs against.
struct Sandbox {
    root: PathBuf,
    repo: PathBuf,
    stubs: PathBuf,
    sysbin: PathBuf,
    home: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("gate-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let sandbox = Self {
            repo: root.join("repo"),
            stubs: root.join("stubs"),
            sysbin: root.join("sysbin"),
            home: root.join("home"),
            root,
        };
        for dir in [
            &sandbox.repo.join("scripts"),
            &sandbox.stubs,
            &sandbox.sysbin,
            &sandbox.home,
        ] {
            fs::create_dir_all(dir).expect("create a sandbox directory");
        }
        for tool in SYSTEM_TOOLS {
            if let Some(found) = which(tool) {
                symlink(found, sandbox.sysbin.join(tool)).expect("link a system tool");
            }
        }
        install_stub_tools(&sandbox.stubs);
        let repo = &sandbox.repo;
        fs::write(repo.join("Cargo.toml"), "[workspace]\nmembers = []\n").expect("write manifest");
        fs::write(
            repo.join("rust-toolchain.toml"),
            format!(
                "[toolchain]\nchannel = \"{CHANNEL}\"\ncomponents = [\"rustfmt\", \"clippy\"]\n"
            ),
        )
        .expect("write toolchain pin");
        fs::write(repo.join(".gitignore"), "/target\n").expect("write gitignore");
        fs::write(repo.join("tracked.txt"), "tracked\n").expect("write tracked file");
        symlink(real_script(), repo.join("scripts/gate.sh")).expect("link the script under test");
        sandbox.git(&["init", "-q"]);
        sandbox.git(&["add", "-A"]);
        sandbox.git(&["commit", "-q", "-m", "fixture"]);
        sandbox
    }

    /// Run git inside the fixture repository with a fixed identity.
    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("XDG_CONFIG_HOME")
            .env("GIT_AUTHOR_NAME", "fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_NAME", "fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// The gate command with a hermetic environment: only `PATH`, `HOME` and
    /// the scratch-sweep root override (so the sweep never touches the real
    /// containment root).
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(self.repo.join("scripts/gate.sh"));
        command
            .args(args)
            .current_dir(&self.repo)
            .env_clear()
            .env(
                "PATH",
                format!("{}:{}", self.stubs.display(), self.sysbin.display()),
            )
            .env("HOME", &self.home)
            .env("NASK_TEST_ENV_ROOT", self.root.join("nask-test-env"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn run(&self, args: &[&str]) -> Run {
        let mut command = self.command(args);
        Run::from_output(&retry_busy(|| command.output()))
    }

    fn spawn(&self, args: &[&str]) -> Background {
        let mut command = self.command(args);
        Background {
            child: Some(retry_busy(|| command.spawn())),
            release: self.stubs.join("release"),
        }
    }

    /// Configure the stubs on `PATH`.
    fn set(&self, file: &str, contents: &str) {
        write_config(&self.stubs, file, contents);
    }

    fn remove_stub_tools(&self) {
        for tool in ["cargo", "rustc"] {
            fs::remove_file(self.stubs.join(tool)).expect("remove a stub tool");
        }
    }

    fn calls(&self) -> Vec<String> {
        read_calls(&self.stubs)
    }

    /// Stub invocations that are not `--version` probes.
    fn step_calls(&self) -> Vec<String> {
        step_calls_in(&self.stubs)
    }

    fn gate_dir(&self) -> PathBuf {
        self.repo.join("target/gate")
    }

    fn wait_for(&self, file: &str) {
        let path = self.stubs.join(file);
        let deadline = Instant::now() + Duration::from_secs(30);
        while !path.exists() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {}",
                path.display()
            );
            sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

/// The first line that starts with `prefix`.
fn line_starting<'a>(text: &'a str, prefix: &str) -> &'a str {
    text.lines()
        .find(|line| line.starts_with(prefix))
        .unwrap_or_else(|| panic!("no line starting with {prefix:?} in:\n{text}"))
}

fn done_line(text: &str) -> &str {
    line_starting(text, "DONE ")
}

fn step_row<'a>(text: &'a str, step: &str) -> &'a str {
    line_starting(text, &format!("STEP name={step} "))
}

/// The value of `key=value` on a summary line (bare or double-quoted).
fn field<'a>(line: &'a str, key: &str) -> &'a str {
    let marker = format!(" {key}=");
    let start = line
        .find(&marker)
        .unwrap_or_else(|| panic!("no {key}= field in {line:?}"))
        + marker.len();
    let rest = &line[start..];
    rest.strip_prefix('"')
        .map_or_else(|| rest.split(' ').next(), |quoted| quoted.split('"').next())
        .unwrap_or_default()
}

/// The seven documented commands as the stubs record them, at `jobs` jobs.
fn documented_commands(jobs: u32) -> Vec<String> {
    vec![
        "cargo fmt --all -- --check".to_owned(),
        format!("cargo clippy --workspace --all-targets -j {jobs} -- -D warnings"),
        format!("cargo test --workspace --no-fail-fast -j {jobs}"),
        format!("cargo doc --no-deps -j {jobs} [RUSTDOCFLAGS=-D warnings]"),
        "cargo xtask placement".to_owned(),
        "cargo audit".to_owned(),
        "cargo deny check".to_owned(),
    ]
}

/// The same commands when no `-j` is given: cargo chooses from the machine.
fn documented_commands_auto() -> Vec<String> {
    vec![
        "cargo fmt --all -- --check".to_owned(),
        "cargo clippy --workspace --all-targets -- -D warnings".to_owned(),
        "cargo test --workspace --no-fail-fast".to_owned(),
        "cargo doc --no-deps [RUSTDOCFLAGS=-D warnings]".to_owned(),
        "cargo xtask placement".to_owned(),
        "cargo audit".to_owned(),
        "cargo deny check".to_owned(),
    ]
}

// ---------------------------------------------------------------------------
// Interface: entry point, commands, jobs, step selection, usage, help
// ---------------------------------------------------------------------------

#[test]
fn script_is_an_executable_env_bash_script() {
    let script = real_script();
    let text = fs::read_to_string(&script).expect("the script must exist");
    assert_eq!(text.lines().next(), Some("#!/usr/bin/env bash"));
    let mode = fs::metadata(&script)
        .expect("stat the script")
        .permissions()
        .mode();
    assert_ne!(mode & 0o111, 0, "the script must be executable: {mode:o}");
}

#[test]
fn runs_from_any_working_directory() {
    let sandbox = Sandbox::new("any-cwd");
    let mut command = sandbox.command(&["fmt"]);
    command.current_dir(&sandbox.root);
    let run = Run::from_output(&retry_busy(|| command.output()));
    assert_eq!(run.code, 0, "{}", run.report());
    let repo = sandbox.repo.display().to_string();
    assert!(
        run.out.contains(&format!(" root={repo} ")),
        "the script must resolve its own repository root:\n{}",
        run.out
    );
    assert!(sandbox.gate_dir().join("latest.summary").exists());
}

#[test]
fn all_steps_run_the_documented_commands_in_order_and_exit_zero() {
    let sandbox = Sandbox::new("all-pass");
    let run = sandbox.run(&[]);
    assert_eq!(run.code, 0, "{}", run.report());
    assert_eq!(sandbox.step_calls(), documented_commands_auto());
    let done = done_line(&run.out);
    assert!(done.starts_with("DONE fails=0 "), "{done}");
    assert_eq!(field(done, "verdict"), "PASS");
    assert_eq!(field(done, "scope"), "full");
    assert_eq!(field(done, "exit"), "0");
}

/// The sweep before the test step prunes aged entries of the containment
/// root and aged bare `nask-*` leftovers beside it, and spares fresh entries,
/// the root itself, and every non-nask resident — aged or fresh.
#[test]
fn the_test_step_sweeps_aged_scratch_and_spares_fresh_scratch() {
    let sandbox = Sandbox::new("sweep");
    let root = sandbox.root.join("nask-test-env");
    fs::create_dir_all(&root).expect("create the scratch root");
    let pid = std::process::id();
    let aged_child = root.join(format!("nask-aged-child-{pid}"));
    let fresh_child = root.join(format!("nask-fresh-child-{pid}"));
    let aged_bare = sandbox.root.join(format!("nask-aged-bare-{pid}"));
    let fresh_bare = sandbox.root.join(format!("nask-fresh-bare-{pid}"));
    let aged_foreign = sandbox.root.join(format!("not-nask-aged-{pid}"));
    for path in [
        &aged_child,
        &fresh_child,
        &aged_bare,
        &fresh_bare,
        &aged_foreign,
    ] {
        fs::write(path, "scratch").expect("write a scratch entry");
    }
    let three_hours_ago = SystemTime::now() - Duration::from_hours(3);
    for path in [&aged_child, &aged_bare, &aged_foreign] {
        fs::File::options()
            .write(true)
            .open(path)
            .expect("open a scratch entry")
            .set_modified(three_hours_ago)
            .expect("age a scratch entry");
    }

    let run = sandbox.run(&["test"]);
    assert_eq!(run.code, 0, "{}", run.report());
    assert!(!aged_child.exists(), "an aged root child is pruned");
    assert!(!aged_bare.exists(), "an aged bare nask-* entry is pruned");
    assert!(fresh_child.exists(), "a fresh root child survives");
    assert!(fresh_bare.exists(), "a fresh bare nask-* entry survives");
    assert!(
        aged_foreign.exists(),
        "an aged non-nask neighbour survives the sweep"
    );
    assert!(root.exists(), "the containment root itself survives");
    assert!(sandbox.repo.exists(), "non-nask residents are untouched");
}

#[test]
fn the_jobs_option_sets_the_parallelism_of_the_cargo_steps_that_take_it() {
    let variants: [&[&str]; 4] = [&["-j", "2"], &["--jobs", "2"], &["--jobs=2"], &["-j2"]];
    for (index, args) in variants.into_iter().enumerate() {
        let sandbox = Sandbox::new(&format!("jobs-{index}"));
        let run = sandbox.run(args);
        assert_eq!(run.code, 0, "{args:?}: {}", run.report());
        assert_eq!(sandbox.step_calls(), documented_commands(2), "{args:?}");
        assert_eq!(field(line_starting(&run.out, "PLAN "), "jobs"), "2");
    }
}

#[test]
fn the_default_gate_omits_the_jobs_flag_so_cargo_chooses() {
    let sandbox = Sandbox::new("jobs-auto");
    let run = sandbox.run(&[]);
    assert_eq!(run.code, 0, "{}", run.report());
    assert_eq!(sandbox.step_calls(), documented_commands_auto());
    assert_eq!(field(line_starting(&run.out, "PLAN "), "jobs"), "auto");
}

#[test]
fn an_explicit_jobs_five_is_passed_to_the_cargo_steps() {
    let sandbox = Sandbox::new("jobs-five");
    let run = sandbox.run(&["-j", "5"]);
    assert_eq!(run.code, 0, "{}", run.report());
    assert_eq!(sandbox.step_calls(), documented_commands(5));
    assert_eq!(field(line_starting(&run.out, "PLAN "), "jobs"), "5");
}

#[test]
fn a_bad_jobs_value_is_a_usage_error() {
    let sandbox = Sandbox::new("bad-jobs");
    let variants: [&[&str]; 5] = [
        &["-j", "0"],
        &["-j", "many"],
        &["--jobs="],
        &["-j"],
        &["--jobs", "-3"],
    ];
    for args in variants {
        let run = sandbox.run(args);
        assert_eq!(run.code, 2, "{args:?}: {}", run.report());
    }
    assert!(sandbox.calls().is_empty(), "a usage error must run nothing");
}

#[test]
fn named_steps_run_alone_in_canonical_order_and_the_rest_are_skipped() {
    let sandbox = Sandbox::new("subset");
    let run = sandbox.run(&["clippy", "fmt"]);
    assert_eq!(run.code, 0, "{}", run.report());
    assert_eq!(sandbox.step_calls(), documented_commands_auto()[..2]);
    for step in ["test", "doc", "placement", "audit", "deny"] {
        assert_eq!(field(step_row(&run.out, step), "result"), "skipped");
    }
    let done = done_line(&run.out);
    assert_eq!(field(done, "scope"), "partial");
    assert_eq!(field(done, "pass"), "2");
    assert_eq!(field(done, "skipped"), "5");
    assert_eq!(field(done, "fails"), "0");
}

#[test]
fn skip_removes_steps_from_the_default_selection() {
    let sandbox = Sandbox::new("skip");
    let run = sandbox.run(&["--skip", "test", "--skip=doc,audit"]);
    assert_eq!(run.code, 0, "{}", run.report());
    let expected = documented_commands_auto();
    let wanted = [
        expected[0].as_str(),
        expected[1].as_str(),
        expected[4].as_str(),
        expected[6].as_str(),
    ];
    assert_eq!(sandbox.step_calls(), wanted);
    for step in ["test", "doc", "audit"] {
        assert_eq!(field(step_row(&run.out, step), "result"), "skipped");
    }
    assert_eq!(field(done_line(&run.out), "scope"), "partial");
}

#[test]
fn usage_errors_exit_two_and_run_nothing() {
    let sandbox = Sandbox::new("usage");
    let cases: [(&[&str], &str); 6] = [
        (&["bogus"], "bogus"),
        (&["fmt", "--skip", "nonsense"], "nonsense"),
        (&["--nope"], "--nope"),
        (&["--skip"], "--skip"),
        (
            &["--skip", "fmt,clippy,test,doc,placement,audit,deny"],
            "no steps",
        ),
        (&["--latest", "fmt"], "--latest"),
    ];
    for (args, needle) in cases {
        let run = sandbox.run(args);
        assert_eq!(run.code, 2, "{args:?}: {}", run.report());
        assert!(run.err.contains(needle), "{args:?}: {}", run.report());
        assert!(run.err.contains("--help"), "{args:?}: {}", run.report());
    }
    let unknown = sandbox.run(&["bogus"]);
    for step in STEPS {
        assert!(
            unknown.err.contains(step),
            "valid steps are listed: {}",
            unknown.err
        );
    }
    assert!(sandbox.calls().is_empty(), "a usage error must run nothing");
    assert!(
        !sandbox.gate_dir().exists(),
        "a usage error must not create a record"
    );
}

#[test]
fn help_documents_usage_steps_paths_exit_codes_and_the_async_recipe() {
    let sandbox = Sandbox::new("help");
    for flag in ["--help", "-h"] {
        let run = sandbox.run(&[flag]);
        assert_eq!(run.code, 0, "{flag}: {}", run.report());
        let needles = [
            "Usage:",
            "--latest",
            "--skip",
            "--jobs",
            "Exit codes:",
            "target/gate/latest.summary",
            "target/gate/latest.log",
            "DONE fails=",
            "Async use:",
            "cargo fmt --all -- --check",
            "cargo clippy --workspace --all-targets",
            "cargo test --workspace",
            "RUSTDOCFLAGS",
            "cargo audit",
            "cargo deny check",
            "143",
        ];
        for needle in needles.iter().chain(STEPS.iter()) {
            assert!(
                run.out.contains(needle),
                "help lacks {needle:?}:\n{}",
                run.out
            );
        }
        for code in ["0", "1", "2", "3", "4"] {
            let prefix = format!("{code} ");
            assert!(
                run.out
                    .lines()
                    .any(|line| line.trim_start().starts_with(&prefix)),
                "help lacks a line for exit code {code}:\n{}",
                run.out
            );
        }
    }
    assert!(sandbox.calls().is_empty(), "help must run nothing");
    assert!(
        !sandbox.gate_dir().exists(),
        "help must not create a record"
    );
}

/// Invocations recorded under `dir` that are not `--version` probes.
fn step_calls_in(dir: &Path) -> Vec<String> {
    read_calls(dir)
        .into_iter()
        .filter(|call| !call.contains("--version"))
        .collect()
}

/// Run the gate with `RUSTUP_HOME` pointing at `rustup_home`.
fn run_with_rustup_home(sandbox: &Sandbox, args: &[&str], rustup_home: &Path) -> Run {
    let mut command = sandbox.command(args);
    command.env("RUSTUP_HOME", rustup_home);
    Run::from_output(&retry_busy(|| command.output()))
}

// ---------------------------------------------------------------------------
// Preflight and toolchain discovery
// ---------------------------------------------------------------------------

#[test]
fn a_missing_tool_stops_the_run_before_any_step_and_is_never_a_pass() {
    let sandbox = Sandbox::new("missing-audit");
    sandbox.set("probe-rc.audit", "101");
    let run = sandbox.run(&[]);
    assert_eq!(run.code, 3, "{}", run.report());
    assert!(
        sandbox.step_calls().is_empty(),
        "nothing may run: {:?}",
        sandbox.step_calls()
    );
    assert!(
        run.out.contains("PREFLIGHT tool=cargo-audit "),
        "{}",
        run.out
    );
    assert!(
        run.out.contains("mise install"),
        "the fix is named: {}",
        run.out
    );
    let done = done_line(&run.out);
    assert_eq!(field(done, "verdict"), "UNRUNNABLE");
    assert_eq!(field(done, "exit"), "3");
    assert_ne!(field(done, "fails"), "0");
    for step in STEPS {
        assert_eq!(
            field(step_row(&run.out, step), "result"),
            "unrunnable",
            "{step}"
        );
    }
}

#[test]
fn missing_cargo_without_a_pinned_toolchain_is_reported_with_the_fix() {
    let sandbox = Sandbox::new("no-cargo");
    sandbox.remove_stub_tools();
    let run = sandbox.run(&[]);
    assert_eq!(run.code, 3, "{}", run.report());
    assert!(run.out.contains("PREFLIGHT tool=cargo "), "{}", run.out);
    assert!(
        run.out
            .contains(&format!("rustup toolchain install {CHANNEL}")),
        "the fix names the pinned channel: {}",
        run.out
    );
    assert!(sandbox.calls().is_empty(), "nothing may run");
}

#[test]
fn the_pinned_toolchain_is_used_when_cargo_is_not_on_path() {
    let sandbox = Sandbox::new("fallback-env");
    sandbox.remove_stub_tools();
    let rustup_home = sandbox.root.join("rustup");
    let bin = install_toolchain(&rustup_home);
    let run = run_with_rustup_home(&sandbox, &[], &rustup_home);
    assert_eq!(run.code, 0, "{}", run.report());
    assert_eq!(step_calls_in(&bin), documented_commands_auto());
    let toolchain = line_starting(&run.out, "TOOLCHAIN ");
    assert_eq!(field(toolchain, "source"), bin.display().to_string());
}

#[test]
fn the_pinned_toolchain_is_searched_under_home_when_rustup_home_is_unset() {
    let sandbox = Sandbox::new("fallback-home");
    sandbox.remove_stub_tools();
    let bin = install_toolchain(&sandbox.home.join(".rustup"));
    let run = sandbox.run(&[]);
    assert_eq!(run.code, 0, "{}", run.report());
    assert_eq!(step_calls_in(&bin), documented_commands_auto());
}

#[test]
fn a_complete_toolchain_on_path_wins_over_the_pinned_fallback() {
    let sandbox = Sandbox::new("path-wins");
    let rustup_home = sandbox.root.join("rustup");
    let bin = install_toolchain(&rustup_home);
    let run = run_with_rustup_home(&sandbox, &[], &rustup_home);
    assert_eq!(run.code, 0, "{}", run.report());
    assert_eq!(sandbox.step_calls(), documented_commands_auto());
    assert!(read_calls(&bin).is_empty(), "the fallback must stay unused");
    assert_eq!(
        field(line_starting(&run.out, "TOOLCHAIN "), "source"),
        "path"
    );
}

#[test]
fn an_incomplete_toolchain_on_path_falls_back_to_the_pinned_one_as_a_whole() {
    let sandbox = Sandbox::new("partial-path");
    sandbox.set("probe-rc.fmt", "101");
    let rustup_home = sandbox.root.join("rustup");
    let bin = install_toolchain(&rustup_home);
    let run = run_with_rustup_home(&sandbox, &[], &rustup_home);
    assert_eq!(run.code, 0, "{}", run.report());
    assert_eq!(step_calls_in(&bin), documented_commands_auto());
    assert!(
        sandbox.step_calls().is_empty(),
        "no step may run on the incomplete PATH toolchain"
    );
    assert_eq!(
        field(line_starting(&run.out, "TOOLCHAIN "), "source"),
        bin.display().to_string()
    );
}

#[test]
fn preflight_checks_only_the_tools_the_selected_steps_need() {
    let sandbox = Sandbox::new("scoped-preflight");
    sandbox.set("probe-rc.audit", "101");
    sandbox.set("probe-rc.deny", "101");
    let run = sandbox.run(&["fmt", "clippy"]);
    assert_eq!(run.code, 0, "{}", run.report());
    assert!(
        sandbox
            .calls()
            .iter()
            .all(|call| !call.contains("audit") && !call.contains("deny")),
        "unneeded tools must not be probed: {:?}",
        sandbox.calls()
    );
    for step in ["audit", "deny"] {
        let run = sandbox.run(&[step]);
        assert_eq!(run.code, 3, "{step}: {}", run.report());
    }
}

// ---------------------------------------------------------------------------
// Outcomes: pass, fail, unrunnable and the exit codes they map to
// ---------------------------------------------------------------------------

#[test]
fn a_failing_step_exits_one_and_is_marked_while_the_other_steps_still_run() {
    let sandbox = Sandbox::new("one-fail");
    sandbox.set("rc.clippy", "101");
    let run = sandbox.run(&[]);
    assert_eq!(run.code, 1, "{}", run.report());
    assert_eq!(
        sandbox.step_calls(),
        documented_commands_auto(),
        "every step runs even after a failure"
    );
    let clippy = step_row(&run.out, "clippy");
    assert_eq!(field(clippy, "result"), "fail");
    assert_eq!(field(clippy, "exit"), "101");
    for step in ["fmt", "test", "doc", "placement", "audit", "deny"] {
        assert_eq!(field(step_row(&run.out, step), "result"), "pass", "{step}");
    }
    let done = done_line(&run.out);
    assert_eq!(field(done, "fails"), "1");
    assert_eq!(field(done, "verdict"), "FAIL");
    assert_eq!(field(done, "pass"), "6");
    assert_eq!(field(done, "fail"), "1");
    assert_eq!(field(done, "exit"), "1");
}

#[test]
fn exit_126_and_127_are_unrunnable_never_pass_or_fail() {
    for status in ["126", "127"] {
        let sandbox = Sandbox::new(&format!("unrunnable-{status}"));
        sandbox.set("rc.fmt", status);
        let run = sandbox.run(&[]);
        assert_eq!(run.code, 3, "{status}: {}", run.report());
        let fmt = step_row(&run.out, "fmt");
        assert_eq!(field(fmt, "result"), "unrunnable");
        assert_eq!(field(fmt, "exit"), status);
        let done = done_line(&run.out);
        assert_eq!(field(done, "verdict"), "UNRUNNABLE");
        assert_eq!(field(done, "fails"), "1");
        assert_eq!(field(done, "unrunnable"), "1");
        assert_eq!(field(done, "fail"), "0");
        assert_eq!(field(done, "pass"), "6");
    }
}

#[test]
fn a_failure_outranks_an_unrunnable_step_in_the_exit_code() {
    let sandbox = Sandbox::new("precedence");
    sandbox.set("rc.fmt", "1");
    sandbox.set("rc.deny", "127");
    let run = sandbox.run(&[]);
    assert_eq!(run.code, 1, "{}", run.report());
    let done = done_line(&run.out);
    assert_eq!(field(done, "verdict"), "FAIL");
    assert_eq!(field(done, "fails"), "2");
    assert_eq!(field(done, "fail"), "1");
    assert_eq!(field(done, "unrunnable"), "1");
}

#[test]
fn runs_under_nounset_with_home_unset() {
    let sandbox = Sandbox::new("nounset");
    let mut command = sandbox.command(&[]);
    command.env("SHELLOPTS", "nounset").env_remove("HOME");
    let run = Run::from_output(&retry_busy(|| command.output()));
    assert_eq!(run.code, 0, "{}", run.report());
    assert!(!run.err.contains("unbound variable"), "{}", run.err);
}

// ---------------------------------------------------------------------------
// The result record: summary content, log, pointers, --latest, pruning
// ---------------------------------------------------------------------------

#[test]
fn the_summary_records_head_tools_steps_totals_and_the_done_line() {
    let sandbox = Sandbox::new("summary");
    sandbox.set(
        "out.test",
        concat!(
            "running 2 tests\n",
            "test result: ok. 5 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.10s\n\n",
            "running 1 test\n",
            "test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.20s\n",
        ),
    );
    let run = sandbox.run(&[]);
    assert_eq!(run.code, 0, "{}", run.report());

    let head = sandbox.git(&["rev-parse", "HEAD"]);
    assert_eq!(field(line_starting(&run.out, "REPO "), "head"), head);
    let tree = line_starting(&run.out, "TREE ");
    assert_eq!(field(tree, "state"), "clean");
    assert_eq!(field(tree, "changed"), "0");
    assert!(line_starting(&run.out, "GATE ").contains(" started="));
    assert_eq!(
        field(line_starting(&run.out, "PLAN "), "steps"),
        "fmt,clippy,test,doc,placement,audit,deny"
    );
    for tool in [
        "cargo cargo 9.9.9 (stub)",
        "rustc rustc 9.9.9 (stub)",
        "rustfmt rustfmt 9.9.9 (stub)",
        "clippy clippy 9.9.9 (stub)",
        "cargo-audit cargo-audit 9.9.9 (stub)",
        "cargo-deny cargo-deny 9.9.9 (stub)",
        "node node 9.9.9 (stub)",
    ] {
        assert!(
            run.out.lines().any(|line| line == format!("TOOL {tool}")),
            "no TOOL line for {tool}:\n{}",
            run.out
        );
    }
    for step in STEPS {
        let row = step_row(&run.out, step);
        assert_eq!(field(row, "result"), "pass", "{step}");
        assert_eq!(field(row, "exit"), "0", "{step}");
        assert!(field(row, "secs").parse::<u64>().is_ok(), "{row}");
    }
    let test = step_row(&run.out, "test");
    assert_eq!(field(test, "suites"), "2");
    assert_eq!(field(test, "passed"), "12");
    assert_eq!(field(test, "failed"), "0");
    assert_eq!(field(test, "ignored"), "1");

    let done = done_line(&run.out);
    assert_eq!(field(done, "tree"), "clean");
    assert!(field(done, "secs").parse::<u64>().is_ok(), "{done}");
    assert!(done.contains(" finished="), "{done}");
    assert_eq!(
        run.out.lines().last(),
        Some(done),
        "DONE closes the summary"
    );
    let recorded = fs::read_to_string(sandbox.gate_dir().join("latest.summary"))
        .expect("read the latest summary");
    assert_eq!(run.out, recorded, "stdout is the recorded summary");
}

#[test]
fn test_totals_are_summed_across_suites_including_failures() {
    let sandbox = Sandbox::new("totals");
    sandbox.set("rc.test", "101");
    sandbox.set(
        "out.test",
        concat!(
            "test result: ok. 3 passed; 0 failed; 2 ignored; 0 measured; 0 filtered out; finished in 0.1s\n",
            "test result: FAILED. 4 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.1s\n",
        ),
    );
    let run = sandbox.run(&["test"]);
    assert_eq!(run.code, 1, "{}", run.report());
    let test = step_row(&run.out, "test");
    assert_eq!(field(test, "result"), "fail");
    assert_eq!(field(test, "suites"), "2");
    assert_eq!(field(test, "passed"), "7");
    assert_eq!(field(test, "failed"), "1");
    assert_eq!(field(test, "ignored"), "2");
}

#[test]
fn a_dirty_tree_is_flagged_with_its_changed_paths() {
    let sandbox = Sandbox::new("dirty");
    fs::write(sandbox.repo.join("tracked.txt"), "changed\n").expect("modify a tracked file");
    fs::write(sandbox.repo.join("untracked.txt"), "new\n").expect("add an untracked file");
    let run = sandbox.run(&["fmt"]);
    assert_eq!(
        run.code,
        0,
        "the dirty flag never changes the verdict: {}",
        run.report()
    );
    let tree = line_starting(&run.out, "TREE ");
    assert_eq!(field(tree, "state"), "dirty");
    assert_eq!(field(tree, "changed"), "2");
    let lines: Vec<&str> = run.out.lines().collect();
    assert!(lines.contains(&"CHANGED  M tracked.txt"), "{}", run.out);
    assert!(lines.contains(&"CHANGED ?? untracked.txt"), "{}", run.out);
    assert!(run.out.contains("NOTE tree is dirty"), "{}", run.out);
    assert_eq!(field(done_line(&run.out), "tree"), "dirty");
}

#[test]
fn a_long_list_of_changed_paths_is_capped_and_still_counted() {
    let sandbox = Sandbox::new("many-changes");
    for index in 0..25 {
        fs::write(sandbox.repo.join(format!("extra-{index:02}.txt")), "x\n").expect("add a file");
    }
    let run = sandbox.run(&["fmt"]);
    assert_eq!(field(line_starting(&run.out, "TREE "), "changed"), "25");
    let listed = run
        .out
        .lines()
        .filter(|line| line.starts_with("CHANGED ??"))
        .count();
    assert_eq!(listed, 20, "{}", run.out);
    assert!(run.out.contains("CHANGED ... and 5 more"), "{}", run.out);
}

#[test]
fn every_run_leaves_a_log_and_summary_with_latest_pointers_under_target_gate() {
    let sandbox = Sandbox::new("records");
    let first = sandbox.run(&["fmt"]);
    let second = sandbox.run(&[]);
    let gate = sandbox.gate_dir();
    for pointer in ["latest.summary", "latest.log"] {
        let metadata = fs::symlink_metadata(gate.join(pointer)).expect("pointer exists");
        assert!(metadata.file_type().is_symlink(), "{pointer} is a symlink");
    }
    let summary = fs::canonicalize(gate.join("latest.summary")).expect("resolve the summary");
    let log = fs::canonicalize(gate.join("latest.log")).expect("resolve the log");
    let name = summary.file_name().and_then(|n| n.to_str()).expect("name");
    assert!(
        name.starts_with("run-") && name.ends_with(".summary"),
        "{name}"
    );
    assert_eq!(
        log.with_extension("summary"),
        summary,
        "log and summary pair up"
    );
    assert_eq!(
        fs::read_to_string(&summary).expect("read summary"),
        second.out
    );
    let log_name = log.file_name().and_then(|n| n.to_str()).expect("log name");
    assert!(
        line_starting(&second.out, "LOG ").ends_with(log_name),
        "the LOG line names the log"
    );
    let log_text = fs::read_to_string(&log).expect("read the log");
    assert!(
        log_text.contains("=== fmt :: cargo fmt --all -- --check"),
        "{log_text}"
    );
    assert!(
        log_text.contains("stub fmt ran"),
        "step output is logged: {log_text}"
    );
    assert_ne!(first.out, second.out, "each run keeps its own record");
    let kept = fs::read_dir(&gate)
        .expect("read the record directory")
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".summary"))
        .count();
    assert_eq!(kept, 3, "two runs plus the latest pointer");
}

#[test]
fn only_the_newest_twenty_runs_are_kept() {
    let sandbox = Sandbox::new("prune");
    for _ in 0..23 {
        let run = sandbox.run(&["fmt"]);
        assert_eq!(run.code, 0, "{}", run.report());
    }
    let count = |suffix: &str| {
        fs::read_dir(sandbox.gate_dir())
            .expect("read the record directory")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("run-") && name.ends_with(suffix))
            .count()
    };
    assert_eq!(count(".summary"), 20);
    assert_eq!(count(".log"), 20);
    assert!(sandbox.gate_dir().join("latest.summary").exists());
    assert!(sandbox.gate_dir().join("latest.log").exists());
}

#[test]
fn latest_prints_the_newest_summary_and_its_verdict_without_running_anything() {
    let sandbox = Sandbox::new("latest");
    sandbox.set("rc.deny", "1");
    let first = sandbox.run(&[]);
    assert_eq!(first.code, 1, "{}", first.report());
    let calls_before = sandbox.calls().len();
    let latest = sandbox.run(&["--latest"]);
    assert_eq!(latest.code, 1, "{}", latest.report());
    assert_eq!(latest.out, first.out);
    assert_eq!(sandbox.calls().len(), calls_before, "--latest runs no tool");
    sandbox.set("rc.deny", "0");
    assert_eq!(sandbox.run(&[]).code, 0);
    assert_eq!(sandbox.run(&["--latest"]).code, 0);
}

#[test]
fn latest_without_any_recorded_run_says_so_and_never_exits_zero() {
    let sandbox = Sandbox::new("latest-none");
    let run = sandbox.run(&["--latest"]);
    assert_eq!(run.code, 3, "{}", run.report());
    assert!(run.err.contains("no gate run"), "{}", run.err);
}

#[test]
fn latest_flags_a_record_that_ended_without_a_result() {
    let sandbox = Sandbox::new("latest-aborted");
    let gate = sandbox.gate_dir();
    fs::create_dir_all(&gate).expect("create the record directory");
    fs::write(
        gate.join("run-dead.summary"),
        "GATE run=run-dead started=2026-01-01T00:00:00Z\n",
    )
    .expect("write a summary without a result");
    symlink("run-dead.summary", gate.join("latest.summary")).expect("point latest at it");
    let run = sandbox.run(&["--latest"]);
    assert_eq!(run.code, 3, "{}", run.report());
    assert!(
        run.out
            .lines()
            .last()
            .is_some_and(|line| line.starts_with("STATE aborted")),
        "{}",
        run.out
    );
}

#[test]
fn latest_reports_a_run_in_progress_with_exit_four() {
    let sandbox = Sandbox::new("latest-running");
    sandbox.set("hold.test", "");
    let background = sandbox.spawn(&[]);
    sandbox.wait_for("started.test");
    let latest = sandbox.run(&["--latest"]);
    assert_eq!(latest.code, 4, "{}", latest.report());
    assert!(latest.out.starts_with("GATE run="), "{}", latest.out);
    assert!(!latest.out.lines().any(|line| line.starts_with("DONE ")));
    assert_eq!(field(step_row(&latest.out, "fmt"), "result"), "pass");
    assert!(
        latest
            .out
            .lines()
            .last()
            .is_some_and(|line| line.starts_with("STATE running")),
        "{}",
        latest.out
    );
    background.release();
    assert_eq!(background.finish().code, 0);
}

#[test]
fn a_toolchain_that_differs_from_the_pin_is_noted_but_does_not_fail_the_run() {
    let sandbox = Sandbox::new("pin");
    let matching = sandbox.run(&["fmt"]);
    let toolchain = line_starting(&matching.out, "TOOLCHAIN ");
    assert_eq!(field(toolchain, "pinned"), CHANNEL);
    assert_eq!(field(toolchain, "rustc"), "match");
    sandbox.set("version.rustc", "1.0.0");
    let differing = sandbox.run(&["fmt"]);
    assert_eq!(differing.code, 0, "{}", differing.report());
    assert_eq!(
        field(line_starting(&differing.out, "TOOLCHAIN "), "rustc"),
        "mismatch"
    );
    assert!(
        differing
            .out
            .contains("NOTE rustc does not match the pinned"),
        "{}",
        differing.out
    );
}

#[test]
fn a_killed_linker_is_hinted_on_the_failing_step_only() {
    let sandbox = Sandbox::new("oom");
    sandbox.set("rc.test", "101");
    sandbox.set(
        "err.test",
        "= note: collect2: fatal error: ld terminated with signal 9 [Killed]\n",
    );
    let run = sandbox.run(&["test"]);
    assert_eq!(run.code, 1, "{}", run.report());
    let hint = field(step_row(&run.out, "test"), "hint");
    assert!(
        hint.contains("out of memory") && hint.contains("-j"),
        "{hint}"
    );

    let plain = Sandbox::new("no-hint");
    plain.set("rc.test", "101");
    let run = plain.run(&["test"]);
    assert!(
        !step_row(&run.out, "test").contains(" hint="),
        "{}",
        run.out
    );
}

// ---------------------------------------------------------------------------
// Single runner, signals and isolation
// ---------------------------------------------------------------------------

#[test]
fn a_second_run_is_refused_while_the_first_holds_the_lock() {
    let sandbox = Sandbox::new("lock");
    sandbox.set("hold.test", "");
    let background = sandbox.spawn(&[]);
    sandbox.wait_for("started.test");
    let pointer = fs::read_link(sandbox.gate_dir().join("latest.summary"))
        .expect("the live run has published its record");

    let second = sandbox.run(&["fmt"]);
    assert_eq!(second.code, 4, "{}", second.report());
    assert!(
        second.err.contains(&format!("pid={}", background.pid())),
        "the holder is named: {}",
        second.err
    );
    assert!(second.err.contains("--latest"), "{}", second.err);
    let fmt_runs = |calls: Vec<String>| {
        calls
            .iter()
            .filter(|call| call.starts_with("cargo fmt"))
            .count()
    };
    assert_eq!(
        fmt_runs(sandbox.step_calls()),
        1,
        "the refused run runs nothing"
    );
    assert_eq!(
        fs::read_link(sandbox.gate_dir().join("latest.summary")).expect("pointer"),
        pointer,
        "the refused run leaves the record alone"
    );

    background.release();
    assert_eq!(background.finish().code, 0);
    let third = sandbox.run(&["fmt"]);
    assert_eq!(third.code, 0, "the lock is free again: {}", third.report());
}

/// Send `signal` to a gate that is blocked in its `test` step, then check
/// the exit status, the finalised record, the stopped step and the lock.
fn assert_interrupt_is_handled(name: &str, signal: &str, expected: i32) {
    let sandbox = Sandbox::new(name);
    sandbox.set("hold.test", "");
    let background = sandbox.spawn(&[]);
    sandbox.wait_for("started.test");
    send_signal(signal, background.pid());
    let run = background.finish();
    assert_eq!(run.code, expected, "{}", run.report());

    let done = done_line(&run.out);
    assert_eq!(field(done, "verdict"), "INTERRUPTED");
    assert_eq!(field(done, "exit"), expected.to_string());
    let test = step_row(&run.out, "test");
    assert_eq!(field(test, "result"), "unrunnable");
    assert_eq!(field(test, "reason"), "interrupted");
    assert_eq!(field(step_row(&run.out, "fmt"), "result"), "pass");
    assert_eq!(field(step_row(&run.out, "deny"), "reason"), "not-run");

    fs::write(sandbox.stubs.join("release"), "").expect("release the stub");
    sleep(Duration::from_millis(500));
    assert!(
        !sandbox.stubs.join("finished.test").exists(),
        "the running step must be stopped together with the gate"
    );
    let again = sandbox.run(&["fmt"]);
    assert_eq!(again.code, 0, "the lock is free again: {}", again.report());
}

#[test]
fn sigterm_stops_the_step_finalises_the_record_and_releases_the_lock() {
    assert_interrupt_is_handled("sigterm", "TERM", 143);
}

#[test]
fn sigint_stops_the_step_finalises_the_record_and_releases_the_lock() {
    if sigint_is_ignored() {
        eprintln!("skipped: SIGINT is ignored in this process tree, so no child can trap it");
        return;
    }
    assert_interrupt_is_handled("sigint", "INT", 130);
}

#[test]
fn a_run_never_builds_release_or_touches_tracked_files() {
    let sandbox = Sandbox::new("side-effects");
    let run = sandbox.run(&[]);
    assert_eq!(run.code, 0, "{}", run.report());
    for call in sandbox.calls() {
        assert!(!call.contains("--release"), "{call}");
        assert!(!call.starts_with("cargo build"), "{call}");
    }
    assert!(!sandbox.repo.join("target/release").exists());
    assert_eq!(
        sandbox.git(&["status", "--porcelain"]),
        "",
        "a run leaves the tree exactly as it found it"
    );
}

#[test]
fn steps_never_read_the_callers_stdin() {
    let sandbox = Sandbox::new("stdin");
    sandbox.set("stdin.fmt", "");
    let mut command = sandbox.command(&["fmt"]);
    command.stdin(Stdio::piped());
    let mut child = retry_busy(|| command.spawn());
    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(b"typed by a human\n")
        .expect("write to stdin");
    let run = Run::from_output(&child.wait_with_output().expect("wait for the gate"));
    assert_eq!(run.code, 0, "{}", run.report());
    let seen = fs::read_to_string(sandbox.stubs.join("stdin-data.fmt")).expect("stub stdin");
    assert_eq!(seen, "", "a step must not inherit the caller's stdin");
}

#[test]
fn a_missing_flock_is_reported_and_nothing_runs() {
    let sandbox = Sandbox::new("no-flock");
    let _ = fs::remove_file(sandbox.sysbin.join("flock"));
    let run = sandbox.run(&[]);
    assert_eq!(run.code, 3, "{}", run.report());
    assert!(run.err.contains("flock"), "{}", run.err);
    assert!(
        sandbox.calls().is_empty(),
        "nothing may run without the lock"
    );
}

#[test]
fn an_unwritable_record_directory_is_reported_and_never_a_pass() {
    let sandbox = Sandbox::new("no-record");
    fs::write(sandbox.repo.join("target"), "not a directory").expect("block target/");
    let run = sandbox.run(&[]);
    assert_eq!(run.code, 3, "{}", run.report());
    assert!(run.err.contains("target/gate"), "{}", run.err);
    assert!(
        sandbox.calls().is_empty(),
        "nothing may run without a record"
    );
}

#[test]
fn the_script_and_its_help_carry_no_process_vocabulary_or_pending_markers() {
    let script = fs::read_to_string(real_script()).expect("read the script");
    let help = Sandbox::new("hygiene").run(&["--help"]).out;
    for (label, body) in [
        ("scripts/gate.sh", script.as_str()),
        ("--help", help.as_str()),
    ] {
        let findings = scan_text(label, body);
        assert!(
            findings.is_empty(),
            "{label} carries process vocabulary: {:?}",
            findings
                .iter()
                .map(VocabularyFinding::render)
                .collect::<Vec<_>>()
        );
        for marker in ["TODO", "FIXME", "HACK", "XXX", "NASK-"] {
            assert!(!body.contains(marker), "{label} contains {marker}");
        }
    }
}
