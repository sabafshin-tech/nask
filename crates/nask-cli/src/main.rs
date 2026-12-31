// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! nask — thin clap frontend over nask-core.
//!
//! Transport rule: complex content NEVER travels through argv. It goes via
//! stdin (`-`), `--file`, or `@ref` only. Commands an agent types must stay
//! short and trivially quotable.

use std::fmt::Write as _;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, bail};
use clap::FromArgMatches;
use nask::{
    Cli, CodeblockCommands, Commands, ConfigCommands, DocCalloutCommands, DocCategoryCommands,
    DocCommands, DocCommentCommands, DocDetailsCommands, DocFrontmatterCommands, DocItemCommands,
    DocLineCommands, DocLinkCommands, DocRelatedCommands, DocSectionCommands,
    DocSupersedesCommands, DocTableCommands, DocWikilinkCommands, DoctorAreaChoice, IssueCommands,
    IssueCommentCommands, IssueDepsCommands, IssueRelatedCommands, IssueSupersedesCommands,
    ResourceCommands, SubtaskCommands, VaultArchiveCommands, VaultCommands, VaultDoctorCommands,
    VaultIndexCommands, VaultResourcesCommands,
};
// The --json output serializes the shared result DTOs (nask-api) so CLI
// field names match the MCP structuredContent exactly (parity by
// construction). The CLI links the `nask-mcp` library: `nask mcp` runs
// the server in process.
use nask_api::{
    ArchiveHydrateResult, ArchiveInfo, ArchiveInspectResult, ArchiveListResult,
    ArchiveSummaryResult, ArchiveVerifyResult, ConfigCheckResult, ConfigEffectiveResult,
    ConfigEntryDto, ConfigGetResult, ConfigListResult, ConfigSetResult, ConfigWhereResult,
    DeleteRestoreResult, DocDetail, DocLinksResult, DocListError, DocListResult, DocSummary,
    DocTocEntry, DocTocResult, DoctorResult, FmtResult, IssueArchiveResult, IssueLinksResult,
    IssueListResult, IssueSummary, MetaSource, PageInfo, QueryHit, QueryResult, ReindexResult,
    ResourceGetResult, RollupProgress, SubtaskRollup, UnimportedDocSummary, ValidateResult,
};
use nask_core::archive;
use nask_core::author;
use nask_core::codeblock;
use nask_core::comment;
use nask_core::config;
use nask_core::config_edit;
use nask_core::doc::{self, Doc};
use nask_core::edit_ops;
use nask_core::element_ops::{
    CalloutAddOp, CategorySetOp, CodeblockAddOp, CodeblockEditOp, CodeblockRemoveOp, CommentAddOp,
    DepsAddOp, DepsRemoveOp, DetailsAddOp, DetailsEditOp, DetailsRemoveOp, ElementOp,
    FrontmatterRemoveOp, FrontmatterSetJsonOp, FrontmatterSetOp, ItemAddOp, LinkAddOp, LinkEditOp,
    LinkRemoveOp, RelatedAddOp, RelatedRemoveOp, SectionAddOp, SectionDeleteOp, SectionMoveOp,
    SupersedesAddOp, SupersedesRemoveOp, TableInsertColumnOp, TableInsertRowOp, WikilinkAddOp,
    WikilinkEditOp, WikilinkRemoveOp,
};
use nask_core::fmt;
use nask_core::graph;
use nask_core::heading;
use nask_core::hierarchy;
use nask_core::index::{self, SearchScope};
use nask_core::issue::{self, IssueStatus};
use nask_core::links;
use nask_core::lint::{self, FileReport, Finding, Severity};
use nask_core::params as P;
use nask_core::parse::{self, Document};
use nask_core::readiness;
use nask_core::reindex;
use nask_core::resources;
use nask_core::schema::{self, DocSchema};
use nask_core::subtask;
use nask_core::target::{self, normalize_verbatim};
use nask_core::template;
use nask_core::tool_filter::{ToolAnnotation, ToolFilter, ToolGatingConfig};
use nask_core::vault::{Vault, VaultError};
use nask_core::workflow::{InitWorkflow, StatusMachine, TypeMachine};
use serde_yaml::{Mapping, Value};
use unicode_width::UnicodeWidthStr;

/// Exit-code map — the single deterministic mapping point,
/// closing the `search`=2 vs `doc show`=1 divergence. The rg-style
/// convention is documented in the search/lint/links help:
///
/// - `0` — success (and the query family's "matches found")
/// - `1` — clean defined negative, NOT an error: the query family's
///   "no matches", `lint`'s "findings", the links family's "no links /
///   no such doc"
/// - `2` — every error class: usage/parse errors (clap exits 2 itself),
///   validation rejections, stale-expect_version rejections, and any command
///   error that bubbles here (clig.dev Errors: "Return zero exit code
///   on success, non-zero on failure. Map the non-zero exit codes to
///   the most important failure modes.")
///
/// The wrapper keeps the std Termination error rendering (`Error:
/// {err:?}`) so only the exit code changes, never the message.
fn main() {
    if let Err(error) = real_main() {
        eprintln!("Error: {error:?}");
        std::process::exit(nask::EXIT_ERROR);
    }
}

/// Whether this invocation is the `vault doctor` repair path — the
/// exemption from `tools:` gating, resolved from the parsed command
/// path: `nask vault doctor [fix ...]` stays
/// reachable under a deny entry, a `preset: safe`, or a `tools:` block
/// that fails to parse.
///
/// The path is resolved from the UNFILTERED command tree (the filtered
/// tree may hide the very command being detected); an invocation that
/// does not parse at all falls through to the normal gated path, where
/// clap reports it.
fn is_doctor_invocation() -> bool {
    nask::cli_command()
        .try_get_matches_from(std::env::args_os())
        .is_ok_and(|matches| {
            let path = nask::matched_command_path(&matches);
            matches!(
                path.as_slice(),
                [root, doctor, ..] if root == "vault" && doctor == "doctor"
            )
        })
}

#[expect(
    clippy::too_many_lines,
    reason = "clap dispatch: one match arm per command; the body is EPIPE setup plus the command table"
)]
fn real_main() -> anyhow::Result<()> {
    // EPIPE hardening: `doc show <big> | head` and
    // `completion zsh | head` close the pipe while stdout output is
    // still pending. `print!`/`println!` panic on the write failure
    // ("failed printing to stdout: Broken pipe") and clap_complete
    // panics internally ("failed to write completion file") — both
    // would exit 101 with a backtrace. Map those panics to a quiet
    // exit 141 (128 + SIGPIPE), the Unix convention for a consumer
    // that went away. Every other panic keeps the default hook.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if broken_pipe_panic(info) {
            std::process::exit(141);
        }
        default_hook(info);
    }));

    tracing_subscriber::fmt()
        // MCP spec: stdout is reserved for JSON-RPC frames — logs MUST go to
        // stderr. `nask search` output must stay machine-parseable too.
        .with_writer(std::io::stderr)
        // NO_COLOR is honored through the single color decision point.
        .with_ansi(nask::color_enabled())
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();

    // ── Tool gating: discover vault, load tools config, filter CLI ─────
    let cli = if let Ok(vault) = Vault::discover_with_env(&std::env::current_dir()?) {
        let annotations = tool_annotations_for_cli();
        let config = vault.tool_gating_config().unwrap_or_else(|e| {
            eprintln!("nask: tools config parse warning: {e}; all tools enabled");
            ToolGatingConfig::default()
        });
        // The `doctor` repair path is exempt from gating — the
        // exemption is keyed on the exact root command token, so a
        // gated `doctor` (a deny entry or `preset: safe`) and a
        // `tools:` block that fails to parse both stay reachable;
        // `doctor` reports config problems itself.
        if is_doctor_invocation() {
            nask::parse()
        } else {
            match ToolFilter::new(config, &annotations) {
                Ok(filter) if !filter.is_empty() => {
                    // Gating applied: hidden leaves + parse-time
                    // rejection of the gated commands themselves
                    // (hiding alone would be concealment).
                    let filtered_cmd = nask::filtered_command(&filter);
                    let mut matches = filtered_cmd.get_matches_from(std::env::args_os());
                    let path = nask::matched_command_path(&matches);
                    if let Some(tool) = nask::gated_command_tool(&path, &filter) {
                        eprintln!(
                            "nask: {} is disabled by the vault's tools config (tool {tool}); \
                             remove the gate in .nask/nask.yaml to enable it",
                            path.join(" ")
                        );
                        std::process::exit(nask::EXIT_ERROR);
                    }
                    Cli::from_arg_matches_mut(&mut matches).unwrap_or_else(|e| {
                        eprintln!("{e}");
                        std::process::exit(nask::EXIT_ERROR);
                    })
                }
                Ok(_) => {
                    // No gating — the default parse path (the prepared
                    // tree keeps a single construction site).
                    nask::parse()
                }
                Err(e) => {
                    eprintln!("nask: tools config error: {e}");
                    std::process::exit(nask::EXIT_ERROR);
                }
            }
        }
    } else {
        // No vault found — all tools enabled.
        nask::parse()
    };

    match cli.command {
        Commands::Init {
            prefix,
            workflow,
            write_full,
        } => cmd_init(prefix.as_deref(), workflow.into(), write_full),
        Commands::Read {
            target,
            range,
            all,
            mode,
            section,
            map_free,
            json,
            depth,
            edge,
            direction,
            to,
        } => {
            let args = UnifiedReadArgs {
                target: &target,
                range: range.as_deref(),
                all,
                mode: &mode,
                section: section.as_deref(),
                map_free,
                json,
                depth,
                edge: edge.as_deref(),
                direction: direction.as_deref(),
                to: to.as_deref(),
                scope: ReadScope::Any,
            };
            cmd_unified_read(&args)
        }
        Commands::Edit {
            target,
            expect_version,
            kind,
            range,
            section,
            content,
            anchor,
            anchor_only,
            batch,
            dry_run,
            json,
            include_text,
        } => {
            let expect_version = expect_version.unwrap_or_default();
            cmd_unified_edit(&UnifiedEditArgs {
                target: &target,
                expect_version: &expect_version,
                kind: &kind,
                range: range.as_deref(),
                section: section.as_deref(),
                content: content.as_deref(),
                anchor: anchor.as_deref(),
                anchor_only,
                batch: batch.as_deref(),
                dry_run,
                json,
                include_text,
            })
        }
        // The unified soft-delete/restore surface. The porcelain
        // `doc delete` / `issue delete` verbs route through the same core
        // seams (cmd_doc / cmd_issue below); these top-level commands are
        // the MCP `delete`/`restore` tool faces and resolve doc-or-issue
        // by the shared target resolver.
        Commands::Delete {
            target: target_ref,
            expect_version,
            json,
        } => {
            let vault = vault_from_cwd()?;
            // `--expect-version -` reads the token from stdin.
            let expect_version = read_expect_version(&expect_version)?;
            // The register entry owns the file's identity and the trash
            // cannot carry it: a reference that resolves to a register entry
            // is refused by name, and a reference that resolves to nothing
            // but names a register key is refused the same way. A reference
            // another resolver serves is never shadowed by the register, and
            // an ambiguous reference is the resolver's own answer — reporting
            // it as a register refusal would hide both candidates.
            let resolved = match target::resolve(&vault, &target_ref) {
                Ok(resolved) => resolved,
                Err(error @ target::TargetError::Ambiguous { .. }) => {
                    return Err(error.into());
                }
                Err(error) => {
                    if target::registered_reference(&vault, &target_ref) {
                        bail!(
                            "delete does not apply to a registered file: {target_ref} is \
                             declared in managed_paths in nask.yaml"
                        );
                    }
                    return Err(error.into());
                }
            };
            if resolved.protection_context(&vault).is_registered() {
                bail!(
                    "delete does not apply to a registered file: {target_ref} is declared in \
                     managed_paths in nask.yaml"
                );
            }
            let (id, kind, location) = match &resolved {
                target::Target::ImportedDoc { id, .. } => {
                    let destination =
                        doc::delete_doc_checked(&vault, &target_ref, &expect_version)?;
                    (
                        id.clone().unwrap_or_else(|| target_ref.clone()),
                        "doc".to_string(),
                        destination,
                    )
                }
                target::Target::LiveIssue { id, .. } => {
                    let destination =
                        issue::delete_issue_checked(&vault, &target_ref, &expect_version)?;
                    (id.clone(), "issue".to_string(), destination)
                }
                other => {
                    bail!(
                        "delete does not apply to a {} target: only docs and issues can be soft-deleted",
                        other.kind().wire_name()
                    )
                }
            };
            let result = DeleteRestoreResult {
                id,
                kind,
                action: "delete".to_string(),
                location: nask_core::graph::vault_relative_path(&vault, &location),
            };
            if json {
                print_json(&result);
            } else {
                println!(
                    "deleted {} {} -> {}",
                    result.kind, result.id, result.location
                );
            }
            Ok(())
        }
        Commands::Restore { target, json } => {
            let vault = vault_from_cwd()?;
            // Doc restoration first (primary address: frontmatter id or
            // stem); fall through to the trash-archive issue record.
            let result = match doc::restore_doc(&vault, &target) {
                Ok(path) => {
                    let id = doc::read_doc(&vault, &path.display().to_string())
                        .ok()
                        .and_then(|d| d.field_str("id"))
                        .unwrap_or_else(|| target.clone());
                    DeleteRestoreResult {
                        id,
                        kind: "doc".to_string(),
                        action: "restore".to_string(),
                        location: nask_core::graph::vault_relative_path(&vault, &path),
                    }
                }
                // Both a doc-side miss and a doc-side register clause leave
                // the issue stage open: a register key has no trash record,
                // yet the same raw reference may name a trashed issue, so
                // the register clause is a doc-side miss for the combined
                // restore rather than a verdict on it.
                Err(doc_err @ (doc::DocError::NotFound(_) | doc::DocError::Registered { .. })) => {
                    // The doc side WAS searched, and its error carries the
                    // resolution info (trashed candidates / ambiguity / the
                    // register clause). Keep it through the fall-through: on
                    // a combined no-match say both sides were consulted and
                    // compose the doc-side diagnostic — the issue-side
                    // wording alone falsely claims the doc side was never
                    // checked.
                    match issue::restore_issue(&vault, &target) {
                        Ok(path) => {
                            let id = issue::read_issue(&vault, &target)
                                .map_or_else(|_| target.clone(), |i| i.id);
                            DeleteRestoreResult {
                                id,
                                kind: "issue".to_string(),
                                action: "restore".to_string(),
                                location: nask_core::graph::vault_relative_path(&vault, &path),
                            }
                        }
                        // A register clause from the issue stage is that
                        // stage's own conversion of its miss, not a second
                        // answer: both stages were consulted.
                        Err(
                            issue::IssueError::NotFound(_) | issue::IssueError::Registered { .. },
                        ) => {
                            if matches!(doc_err, doc::DocError::Registered { .. }) {
                                return Err(anyhow::anyhow!("{doc_err}"));
                            }
                            bail!(
                                "no trashed doc or issue matches {target:?}; doc-side: {doc_err}"
                            );
                        }
                        Err(other) => return Err(anyhow::anyhow!(other)),
                    }
                }
                Err(error) => return Err(anyhow::anyhow!(error)),
            };
            if json {
                print_json(&result);
            } else {
                println!(
                    "restored {} {} -> {}",
                    result.kind, result.id, result.location
                );
            }
            Ok(())
        }
        Commands::Doc { command } => cmd_doc(command),
        Commands::Issue { command } => cmd_issue(command),
        Commands::Search {
            limit,
            quiet,
            json,
            explain,
            query,
        } => cmd_query(&QueryParams {
            scope: SearchScope::All,
            limit,
            quiet,
            json,
            explain,
            query: &query,
        }),
        Commands::Vault { command } => cmd_vault(command),
        Commands::Resource { command } => cmd_resource(command),
        Commands::Mcp {
            http,
            bind,
            port,
            allowed_hosts,
            allowed_origins,
        } => cmd_mcp(http, bind, port, &allowed_hosts, &allowed_origins),
        Commands::Completion { shell } => {
            // The shared command tree (one construction site; clap's
            // debug-assertions stay green).
            let mut cmd = nask::cli_command();
            let name = cmd.get_name().to_string();
            clap_complete::generate(shell, &mut cmd, name, &mut std::io::stdout());
            Ok(())
        }
        Commands::Config { command } => cmd_config(command),
    }
}

/// Whether a panic is a broken-pipe print failure — the `| head` /
/// `| less` case. The CLI can hit two EPIPE panics on a closed stdout:
/// std's `failed printing to stdout: Broken pipe (os error 32)` and
/// `clap_complete`'s internal `failed to write completion file: Os {
/// code: 32, kind: BrokenPipe, ... }`. Payloads are `String` (panic!
/// with format args) or `&str`.
fn broken_pipe_panic(info: &std::panic::PanicHookInfo<'_>) -> bool {
    let text = if let Some(msg) = info.payload().downcast_ref::<&'static str>() {
        Some(*msg)
    } else {
        info.payload().downcast_ref::<String>().map(String::as_str)
    };
    text.is_some_and(is_broken_pipe_message)
}

/// Whether a panic message names a broken pipe — the pipe-specific
/// markers of the two EPIPE payloads above: `Broken pipe` (std) and
/// `BrokenPipe` (the `ErrorKind` debug in `clap_complete`'s payload).
/// Deliberately narrow — a stdout write failure that is NOT a broken
/// pipe (e.g. ENOSPC/EIO: `failed printing to stdout: No space left on
/// device`) must keep the default hook and panic loudly; only the
/// consumer-went-away case exits 141 quietly.
fn is_broken_pipe_message(msg: &str) -> bool {
    msg.contains("Broken pipe") || msg.contains("BrokenPipe")
}

/// `nask config ...`: the config surface.
/// Read subcommands compose the core registry readers; writes compose the
/// shared validate-the-result pipeline (the same seam the MCP
/// `config_set` tool uses); `schema` is the absorbed editor-schema
/// tooling; `edit` is the interactive escape hatch.
#[expect(
    clippy::too_many_lines,
    reason = "one match arm per config subcommand; each arm is a thin render of a shared core call"
)]
fn cmd_config(command: ConfigCommands) -> anyhow::Result<()> {
    match command {
        ConfigCommands::List { json, file_only } => {
            let vault = vault_from_cwd()?;
            let list = config::list(&vault).context("cannot read the vault config")?;
            let result = ConfigListResult::from_list(&vault, &list);
            if json {
                print_json(&result);
                return Ok(());
            }
            result
                .entries
                .iter()
                .filter(|entry| !file_only || entry.present)
                .for_each(print_config_row);
            result
                .unrecognized
                .iter()
                .for_each(|key| println!("{key} = (unrecognized)"));
            println!("version: {}", result.version);
            Ok(())
        }
        ConfigCommands::Get { key, json, raw } => {
            let vault = vault_from_cwd()?;
            let view = config::get(&vault, &key)?;
            let result = ConfigGetResult::from(&view);
            if json {
                print_json(&result);
                return Ok(());
            }
            if raw {
                if let Some(value) = &result.entry.raw {
                    println!("{value}");
                }
                return Ok(());
            }
            print_config_row(&result.entry);
            println!("version: {}", result.version);
            Ok(())
        }
        ConfigCommands::Effective { json } => {
            let vault = vault_from_cwd()?;
            let effective = config::effective(
                &vault,
                &tool_annotations_for_cli(),
                nask_api::gating::ALWAYS_ENABLED,
            )?;
            let result = ConfigEffectiveResult::from(&effective);
            if json {
                print_json(&result);
                return Ok(());
            }
            println!(
                "workflow: {} (fsm: {})",
                result.workflow.mode, result.workflow.fsm
            );
            println!("sequence: {}", result.workflow.sequence.join(" -> "));
            println!(
                "archive: format={} archive_statuses=[{}]",
                result.archive.format,
                result.archive.archive_statuses.join(", ")
            );
            println!(
                "index.auto={} graph.stale_policy={} lint.blocks={}",
                result.index_auto, result.graph_stale_policy, result.lint_blocks
            );
            if let Some(preset) = &result.tools.preset {
                println!("tools.preset: {preset}");
            }
            println!("tools.enabled: {}", result.tools.enabled.join(", "));
            println!("tools.disabled: {}", result.tools.disabled.join(", "));
            println!("doc_types: {}", result.doc_types.join(", "));
            if !result.issue_fields.is_empty() {
                println!("issue_fields: {}", result.issue_fields.join(", "));
            }
            Ok(())
        }
        ConfigCommands::Where { json } => {
            let vault = vault_from_cwd()?;
            let result = ConfigWhereResult::from_view(&vault, &config::where_is(&vault)?);
            if json {
                print_json(&result);
                return Ok(());
            }
            println!("root: {}", result.root);
            println!(
                "config: {} ({})",
                result.file,
                if result.exists { "exists" } else { "missing" }
            );
            if result.env.is_empty() {
                println!("env: (none)");
            } else {
                for var in &result.env {
                    println!("env: {}={}", var.name, var.value);
                }
            }
            println!("version: {}", result.version);
            Ok(())
        }
        ConfigCommands::Check { json } => {
            let vault = vault_from_cwd()?;
            let check = config::check(&vault, &tool_annotations_for_cli())?;
            let result = ConfigCheckResult::from_check(&vault, &check);
            if json {
                print_json(&result);
            } else if result.ok {
                println!("config ok: {}", result.file);
            } else {
                for finding in &result.findings {
                    println!("error: {finding}");
                }
            }
            if !result.ok {
                // Exit 1: the clean defined negative (findings), the
                // `lint`/query convention — errors keep exit 2.
                std::process::exit(nask::EXIT_NEGATIVE);
            }
            Ok(())
        }
        ConfigCommands::Set {
            key,
            value,
            add,
            remove,
            dry_run,
            expect_version,
            json,
        } => {
            let vault = vault_from_cwd()?;
            // `--expect-version -` reads the token from stdin.
            let expect_version = read_expect_version(&expect_version)?;
            let op = if add {
                config_edit::ConfigOp::Add
            } else if remove {
                config_edit::ConfigOp::Remove
            } else {
                config_edit::ConfigOp::Set
            };
            let written = config_edit::apply(
                &vault,
                op,
                &key,
                Some(&value),
                &expect_version,
                dry_run,
                &tool_annotations_for_cli(),
            )?;
            print_config_write(&ConfigSetResult::from_write(&vault, &written), json);
            Ok(())
        }
        ConfigCommands::Unset {
            key,
            dry_run,
            expect_version,
            json,
        } => {
            let vault = vault_from_cwd()?;
            let written = config_edit::apply(
                &vault,
                config_edit::ConfigOp::Unset,
                &key,
                None,
                &expect_version,
                dry_run,
                &tool_annotations_for_cli(),
            )?;
            print_config_write(&ConfigSetResult::from_write(&vault, &written), json);
            Ok(())
        }
        ConfigCommands::Schema { print, .. } => cmd_config_schema(print),
        ConfigCommands::Edit => {
            let vault = vault_from_cwd()?;
            let path = config::config_path(&vault);
            if !path.exists() {
                anyhow::bail!(
                    "no config file at {} — run nask init first",
                    nask_core::graph::vault_relative_path(&vault, &path)
                );
            }
            let changed = edit_file(&vault, &path)?;
            if changed {
                // Report loader findings after an interactive edit; the
                // user owns the file, so this warns rather than blocks.
                let check = config::check(&vault, &tool_annotations_for_cli())?;
                for finding in &check.findings {
                    eprintln!("config warning: {finding}");
                }
            }
            println!("{}", nask_core::graph::vault_relative_path(&vault, &path));
            Ok(())
        }
    }
}

/// One `config list`/`config get` text row.
fn print_config_row(entry: &ConfigEntryDto) {
    match (&entry.value, &entry.default) {
        (Some(value), _) => {
            let env = if entry.source == "env" { " env" } else { "" };
            println!("{} = {} [{}{}]", entry.key, value, entry.source, env);
        }
        (None, Some(default)) => println!("{} = (unset; default: {default})", entry.key),
        (None, None) => println!("{} = (unset)", entry.key),
    }
}

/// One `config set`/`unset` write result (text or JSON).
fn print_config_write(result: &ConfigSetResult, json: bool) {
    if json {
        print_json(result);
        return;
    }
    if !result.changed {
        println!("unchanged: {}", result.key);
        return;
    }
    let prefix = if result.dry_run { "dry-run: " } else { "" };
    let change = match (&result.old, &result.new) {
        (Some(old), Some(new)) => format!("{old} -> {new}"),
        (Some(old), None) => format!("{old} -> (unset)"),
        (None, Some(new)) => format!("(unset) -> {new}"),
        (None, None) => "(unset)".to_string(),
    };
    println!("{prefix}{} {} = {change}", result.op, result.key);
    println!("version: {}", result.version);
}

/// `nask config schema --print` / `--install`: the JSON Schema
/// (Draft 7) for nask.yaml, for yaml-language-server autocomplete and
/// validation via `yaml.schemas`. CLI-only by decision (the
/// `completion` precedent): editor tooling is host-side configuration,
/// not an agent-facing knowledge-base operation — no MCP tool,
/// `CLI_ONLY` in the parity table.
fn cmd_config_schema(print: bool) -> anyhow::Result<()> {
    if print {
        // Static per the config surface: no vault needed. doc_types
        // overrides change the effective conformance schema
        // (nask://schema), not this document.
        let schema = nask_core::editor::nask_yaml_json_schema();
        println!(
            "{}",
            serde_json::to_string_pretty(&schema).context("cannot serialize the JSON schema")?
        );
        return Ok(());
    }
    let vault = vault_from_cwd()?;
    let settings = nask_core::editor::install_vscode_schema(&vault)
        .with_context(|| format!("cannot install editor schema for {}", vault.root.display()))?;
    println!(
        "installed nask.yaml editor schema: yaml.schemas \".nask/nask-schema.json\" -> \".nask/nask.yaml\" in {}",
        settings.display()
    );
    Ok(())
}

fn cmd_init(prefix: Option<&str>, workflow: InitWorkflow, write_full: bool) -> anyhow::Result<()> {
    let cwd = std::env::current_dir()?;
    match Vault::discover_with_env(&cwd) {
        Ok(existing) => {
            println!(
                "nask vault already initialized at {}",
                existing.root.display()
            );
            return Ok(());
        }
        // A pinned `NASK_VAULT` the cwd cannot satisfy is a loud failure:
        // initialising the cwd would leave the pin naming no vault. When
        // the pinned path resolves to the cwd itself (or lies below it),
        // discovery from the pin walks up to the vault the cwd init
        // creates, so the pin IS satisfied — fall through and initialise
        // here.
        Err(VaultError::EnvVaultNotFound(pinned)) if !pin_within(&pinned, &cwd) => {
            return Err(VaultError::EnvVaultNotFound(pinned).into());
        }
        // A pin that names a vault which exists and does not open is a
        // loud failure as well: the configuration error is the real
        // problem, and initialising the cwd would both leave the pin
        // unsatisfied and bury that error behind a fresh skeleton.
        Err(error @ VaultError::Config(_)) => return Err(error.into()),
        // Plain `NotFound`, or a pin the cwd satisfies: initialise here.
        Err(_) => {}
    }
    let vault = Vault::init_with_workflow(&cwd, prefix.unwrap_or("NASK"), workflow, write_full)?;
    println!("initialized nask vault at {}", vault.root.display());
    Ok(())
}

/// True when `pin` resolves to `dir` itself or below it. The comparison
/// runs on canonical forms: a symlinked or `.`/`..`-spelled pin that
/// resolves inside counts as inside, and a lexical prefix that resolves
/// outside does not.
fn pin_within(pin: &Path, dir: &Path) -> bool {
    canonical_form(pin).starts_with(canonical_form(dir))
}

/// Canonical form of `path` for containment comparison. The whole path
/// is canonicalized when it exists (symlinks and `.`/`..` resolved);
/// otherwise the longest existing ancestor is canonicalized and the
/// not-yet-existing tail is carried over as written — a pinned vault may
/// name a directory below the cwd that does not exist yet. A path with
/// no existing ancestor is compared as written.
fn canonical_form(path: &Path) -> PathBuf {
    for ancestor in path.ancestors() {
        if let Ok(canonical) = fs::canonicalize(ancestor) {
            let canonical = normalize_verbatim(&canonical);
            if let Ok(tail) = path.strip_prefix(ancestor) {
                return canonical.join(tail);
            }
        }
    }
    path.to_path_buf()
}

#[expect(
    clippy::too_many_lines,
    reason = "the doc-family dispatcher routes each porcelain verb to its shared reader; splitting the match would scatter the parity-mapped routing"
)]
fn cmd_doc(command: DocCommands) -> anyhow::Result<()> {
    match command {
        DocCommands::Create {
            doc_type,
            title,
            category,
            body_file,
            path,
            field,
        } => cmd_doc_create(
            &doc_type,
            &title,
            category.as_deref(),
            body_file.as_deref(),
            path.as_deref(),
            &field,
        ),
        DocCommands::Show { params, json } => {
            let vault = vault_from_cwd()?;
            let doc = doc::read_doc(&vault, &params.id)?;
            if json {
                print_json(&doc_detail(&vault, &doc)?);
            } else {
                print!("{}", doc.doc.to_markdown());
                // Print the SHA-256 token.
                println!("version: {}", doc.version());
            }
            Ok(())
        }
        DocCommands::Read {
            id,
            numbered,
            range,
            all,
            json,
        } => {
            // `--numbered` is the explicit spelling of the default
            // `mode:lines` read (the AC's `nask doc read --numbered`);
            // `doc read` always returns the numbered surface.
            let _ = numbered;
            // The doc-scoped alias of the unified read surface: the doc
            // id/stem/path resolves within the DOC family (`resolve_doc`),
            // as `doc show` and every other doc-scoped command does, so a
            // name a document holds is never served as another kind. The
            // numbered read, version token, protected flags and
            // `--all`/`--range` semantics are shared with `nask read`, which
            // stays kind-agnostic and keeps the full precedence. The alias
            // stays on the numbered surface (`full` mode); `nask read --mode
            // map|slice` is the map-first face.
            cmd_unified_read(&UnifiedReadArgs {
                target: &id,
                range: range.as_deref(),
                all,
                mode: "full",
                section: None,
                map_free: false,
                json,
                depth: None,
                edge: None,
                direction: None,
                to: None,
                scope: ReadScope::Doc,
            })
        }
        DocCommands::List { doc_type, json } => {
            let vault = vault_from_cwd()?;
            // An unknown doc_type is a loud error naming the
            // valid types (same gate as the MCP `list` tool) — never a
            // silent empty listing.
            if let Some(wanted) = doc_type.as_deref() {
                doc::validate_doc_type(&vault, wanted)?;
            }
            if json {
                print_doc_list_json(&vault, doc_type.as_deref())
            } else {
                print_doc_list(&vault, doc_type.as_deref())
            }
        }
        DocCommands::Query {
            limit,
            json,
            explain,
            query,
        } => cmd_query(&QueryParams {
            scope: SearchScope::Docs,
            limit,
            quiet: false,
            json,
            explain,
            query: &query,
        }),
        DocCommands::Toc { params, json } => cmd_doc_toc(&params.id, json),
        DocCommands::Line { command } => cmd_doc_line(command),
        DocCommands::Links { params, json } => cmd_doc_links(&params.id, json),
        DocCommands::Delete { id, expect_version } => {
            let vault = vault_from_cwd()?;
            // `--expect-version -` reads the token from stdin.
            let expect_version = read_expect_version(&expect_version)?;
            // The delete carries a mandatory expect_version token for
            // the current bytes; a stale token is a loud rejection.
            let destination = doc::delete_doc_checked(&vault, &id, &expect_version)?;
            println!(
                "{}",
                nask_core::graph::vault_relative_path(&vault, &destination)
            );
            Ok(())
        }
        DocCommands::Edit { id } => {
            let vault = vault_from_cwd()?;
            cmd_doc_edit(&vault, &id)
        }
        DocCommands::Category { command } => cmd_doc_category(command),
        DocCommands::Import {
            paths,
            dry_run,
            skeleton_only,
            raw,
            doc_type,
            expect_version,
        } => cmd_doc_import(
            &paths,
            dry_run,
            skeleton_only,
            raw,
            doc_type.as_deref(),
            &expect_version,
        ),
        DocCommands::Unmanage { path } => cmd_doc_unmanage(&path),
        DocCommands::RepairLinks {
            moved_from,
            moved_to,
            dry_run,
        } => cmd_doc_repair_links(&moved_from, &moved_to, dry_run),
        DocCommands::Rename { params } => cmd_doc_rename(
            &params.id,
            params.new_stem.as_deref(),
            params.path.as_deref(),
            params.expect_version.as_deref().unwrap_or(""),
        ),
        DocCommands::Codeblock { command } => cmd_doc_codeblock(command),
        DocCommands::Details { command } => cmd_doc_details(command),
        DocCommands::Comment { command } => cmd_doc_comment(command),
        DocCommands::Section { command } => cmd_doc_section(command),
        DocCommands::Table { command } => cmd_doc_table(command),
        DocCommands::Item { command } => cmd_doc_item(command),
        DocCommands::Callout { command } => cmd_doc_callout(command),
        DocCommands::Link { command } => cmd_doc_link(command),
        DocCommands::Wikilink { command } => cmd_doc_wikilink(command),
        DocCommands::Related { command } => cmd_doc_related(command),
        DocCommands::Supersedes { command } => cmd_doc_supersedes(command),
        DocCommands::Frontmatter { command } => cmd_doc_frontmatter(command),
    }
}

/// Split a CLI `--section` path into its heading-title segments
/// `/` separates segments; a doubled `//` inside a segment
/// spells a literal `/`, so a heading titled `Design/Details` is
/// addressed as `Design//Details` while `Design/Details` stays the
/// two-segment path selector. The MCP face needs no escape — its
/// section arg is already a JSON array of strings.
fn parse_section_path(raw: &str) -> Vec<String> {
    let mut segments = vec![String::new()];
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '/' if chars.peek() == Some(&'/') => {
                chars.next();
                if let Some(segment) = segments.last_mut() {
                    segment.push('/');
                }
            }
            '/' => segments.push(String::new()),
            other => {
                if let Some(segment) = segments.last_mut() {
                    segment.push(other);
                }
            }
        }
    }
    segments
}

/// `read` (top-level): the unified read surface over any target —
/// doc id/stem/path, issue id, archived issue id, or plain Markdown
/// path. Delegates to the [`nask_core::unified`] layer; text output
/// prints the numbered rows plus the target kind and `expect_version` token;
/// `--json` emits the `UnifiedRead` shape (the numbered-read fields
/// flattened with the target kind).
/// The unified read invocation args — the `UnifiedEditArgs` shape keeps
/// the ten-parameter surface structured (clippy's arg bound).
struct UnifiedReadArgs<'a> {
    target: &'a str,
    range: Option<&'a [usize]>,
    all: bool,
    mode: &'a str,
    section: Option<&'a str>,
    map_free: bool,
    json: bool,
    depth: Option<usize>,
    edge: Option<&'a str>,
    direction: Option<&'a str>,
    to: Option<&'a str>,
    /// Which targets the calling surface serves.
    scope: ReadScope,
}

/// The scope a read surface serves. The resolution itself never changes
/// with the scope — only which resolved targets the surface accepts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadScope {
    /// Every target kind (`nask read`).
    Any,
    /// Documents only (`doc read`): resolve within the doc family, as every
    /// other doc-scoped command does.
    Doc,
    /// Issues only (`issue read`): resolve within the issue family, as every
    /// other issue-scoped command does.
    Issue,
}

/// The reference a read surface actually reads.
///
/// A doc-scoped surface (`doc read`) resolves within the doc family first —
/// the sane rule `doc show` and every other doc-scoped command follows — and
/// reads the resolved file, so a name that a document legitimately holds is
/// never served as some other kind. The kind-agnostic surface reads the
/// caller's reference unchanged, because its precedence is the shared one.
fn read_reference(
    vault: &nask_core::vault::Vault,
    target: &str,
    scope: ReadScope,
) -> anyhow::Result<String> {
    match scope {
        ReadScope::Any => Ok(target.to_string()),
        ReadScope::Doc => Ok(nask_core::target::resolve_doc(vault, target)?
            .path()
            .display()
            .to_string()),
        ReadScope::Issue => match nask_core::target::resolve_issue(vault, target)? {
            // An archived issue is read by id: its path is the JSONL log,
            // not a Markdown record.
            nask_core::target::Target::ArchivedIssue { .. } => Ok(target.to_string()),
            resolved => Ok(resolved.path().display().to_string()),
        },
    }
}

fn cmd_unified_read(args: &UnifiedReadArgs<'_>) -> anyhow::Result<()> {
    let &UnifiedReadArgs {
        target,
        range,
        all,
        mode,
        section,
        map_free,
        json,
        depth,
        edge,
        direction,
        to,
        scope,
    } = args;
    let vault = vault_from_cwd()?;
    let view = match mode {
        "full" => nask_core::unified::ReadView::Full,
        "map" => nask_core::unified::ReadView::Map,
        "slice" => nask_core::unified::ReadView::Slice,
        "markdown" => nask_core::unified::ReadView::Markdown,
        "version" => nask_core::unified::ReadView::Version,
        "integrity" => nask_core::unified::ReadView::Integrity,
        "neighbors" => nask_core::unified::ReadView::Neighbors,
        "path" => nask_core::unified::ReadView::Path,
        other => anyhow::bail!(
            "unknown read mode {other} — valid modes: full, map, slice, markdown, \
             version, integrity, neighbors, path"
        ),
    };
    let section_path: Vec<String> = section.map_or_default(parse_section_path);
    let options = nask_core::unified::ReadViewOptions {
        range: range.map(|bounds| (bounds[0], bounds[1])),
        all,
        section: section_path,
        rows: None,
        depth,
        edge: edge.map(str::to_string),
        direction: direction.map(str::to_string),
        to: to.map(str::to_string),
        refresh: false,
        map_free,
    };
    let reference = read_reference(&vault, target, scope)?;
    let result = nask_core::unified::read_view(&vault, &reference, view, &options)?;
    if json {
        print_json(&result);
        return Ok(());
    }
    match result {
        nask_core::unified::ReadViewResult::Full(read) => {
            render_numbered(&read);
        }
        nask_core::unified::ReadViewResult::Map(map) => {
            render_map(&map.map);
            println!("target: {target}");
            println!("version: {}", map.version);
        }
        nask_core::unified::ReadViewResult::Slice(slice) => {
            render_slice(&slice, target);
        }
        nask_core::unified::ReadViewResult::Markdown(payload) => {
            // The document verbatim on stdout — no target/version
            // trailers, so a redirect captures the exact document.
            print!("{}", payload.content);
        }
        nask_core::unified::ReadViewResult::Version(payload) => {
            // The bare token line — the pipe source for
            // `nask edit <target> --expect-version -`.
            println!("{}", payload.version);
        }
        nask_core::unified::ReadViewResult::Integrity(report) => {
            render_integrity(&report);
        }
        nask_core::unified::ReadViewResult::Neighbors(result) => {
            render_neighbors(&result);
        }
        nask_core::unified::ReadViewResult::Path(result) => {
            render_path(&result);
        }
        nask_core::unified::ReadViewResult::FileUnchanged(stub) => {
            render_unchanged(&stub);
        }
        other => anyhow::bail!("unexpected read result for mode {mode}: {other:?}"),
    }
    Ok(())
}

/// Human rendering of the deterministic vault overview.
fn render_overview(overview: &nask_core::graph::VaultOverview) {
    println!("version: {}", overview.version);
    println!("docs: {}", overview.docs.total);
    for (doc_type, count) in &overview.docs.by_type {
        println!("  {doc_type}: {count}");
    }
    println!(
        "  by source: frontmatter {}, register {}",
        overview.docs.by_source.frontmatter, overview.docs.by_source.register
    );
    if overview.docs.unimported > 0 {
        println!("  (unimported: {})", overview.docs.unimported);
    }
    println!("issues: {}", overview.issues.total);
    for (status, count) in &overview.issues.by_status {
        println!("  {status}: {count}");
    }
    println!("archived: {}", overview.archived);
    println!("orphans: {}", overview.orphans);
    for path in &overview.orphan_preview {
        println!("  orphan: {path}");
    }
    println!("dangling: {}", overview.dangling);
    for (source, target) in &overview.dangling_preview {
        println!("  {target} (from {source})");
    }
    println!(
        "links: {} total, {} resolved, {} unresolved",
        overview.link_integrity.total,
        overview.link_integrity.resolved,
        overview.link_integrity.unresolved
    );
    println!("clusters: {}", overview.clusters.len());
    for cluster in &overview.clusters {
        println!("  size {}: {}", cluster.size, cluster.members.join(", "));
    }
    if overview.preview_truncated {
        println!("note: some previews truncated (payload caps)");
    }
}

/// Human rendering of the typed N-hop neighborhood: the
/// root identity, then one row per hit — depth, edge, kind, identity.
fn render_neighbors(result: &nask_core::unified::NeighborsViewResult) {
    println!(
        "neighbors of {} ({:?}) — depth {} edge {} direction {}, {} result{}:",
        result.node.path,
        result.node.kind,
        result.depth,
        result.edge,
        result.direction,
        result.neighbors.len(),
        if result.truncated { " (truncated)" } else { "" }
    );
    for hit in &result.neighbors {
        let identity = hit
            .node
            .id
            .as_deref()
            .map_or(hit.node.path.clone(), str::to_string);
        println!(
            "  d{} {:9} {:9} {} ({})",
            hit.depth, hit.edge, hit.node.kind, identity, hit.node.path
        );
    }
}

/// Human rendering of the shortest typed path: the node chain
/// with the edges between, or the loud no-path note.
fn render_path(result: &nask_core::unified::PathViewResult) {
    if !result.found {
        println!("no path: {}", result.note.as_deref().unwrap_or_default());
        return;
    }
    println!(
        "path from {} to {} ({} hops):",
        result.from, result.to, result.length
    );
    for (index, node) in result.nodes.iter().enumerate() {
        if let Some(edge) = result.edges.get(index) {
            println!("  --{edge}->");
        }
        println!(
            "  {:9} {} ({})",
            node.kind,
            node.id.as_deref().unwrap_or(node.path.as_str()),
            node.path
        );
    }
}

/// Human rendering of the `file_unchanged` stub: a repeated
/// read of an unchanged body refers the reader back to the earlier
/// result instead of re-emitting the body.
fn render_unchanged(stub: &nask_core::unified::FileUnchangedStub) {
    let range = stub.previous_range.map_or_else(
        || "(whole file)".to_string(),
        |(lo, hi)| format!("({lo}..={hi})"),
    );
    println!(
        "file unchanged since last read — refer to the earlier result for {} {} (expect_version {}, previous range {range})",
        stub.title,
        range_identity(stub.path.as_path()),
        stub.version
    );
}

/// The display identity of a path in the unchanged payload: the file
/// stem when available, else the path itself.
fn range_identity(path: &std::path::Path) -> String {
    path.file_name()
        .and_then(std::ffi::OsStr::to_str)
        .map_or_else(|| path.display().to_string(), str::to_string)
}

/// Human rendering of the document-level link-integrity report:
/// one summary line, then one row per link occurrence —
/// `source:line:col kind status target -> resolved_to`.
fn render_integrity(report: &nask_core::unified::DocIntegrityResult) {
    let summary = report.summary;
    println!(
        "link integrity: {} of {} link{} resolve (self {}, archived {}, unresolved {}, \
         trash {})",
        summary.resolved,
        summary.total,
        if summary.total == 1 { "" } else { "s" },
        summary.self_links,
        summary.archived,
        summary.unresolved,
        summary.trash,
    );
    if report.truncated {
        println!(
            "(truncated at {} entries — see --json for the count summary)",
            nask_core::graph::LINK_REPORT_MAX_ENTRIES
        );
    }
    for entry in &report.entries {
        let mut row = format!(
            "{}:{}:{} {} {} {}",
            entry.source,
            entry.line,
            entry.column,
            entry.kind,
            entry.status.as_str(),
            entry.target
        );
        if let Some(resolved) = &entry.resolved_to {
            let _ = write!(row, " -> {resolved}");
        }
        println!("{row}");
    }
}

/// Human rendering of the canonical section map: one row per
/// section — heading path, level, 1-based inclusive line range, the
/// protected marker, and the section's link inventory.
fn render_map(map: &[nask_core::unified::SectionMapEntry]) {
    for entry in map {
        let indent = "  ".repeat(entry.path.len().saturating_sub(1));
        let mut row = format!(
            "{indent}{} ({}..={})",
            entry.path.last().map_or_default(String::as_str),
            entry.start_line,
            entry.end_line,
        );
        if entry.protected {
            row.push_str(" [protected]");
        }
        if !entry.links.is_empty() {
            let _ = write!(row, " links: {}", entry.links.join(", "));
        }
        println!("{row}");
    }
}

/// Human rendering for the slice view: the map, target and version
/// header, numbered lines with truncation markers, and the per-line cap
/// note.
fn render_slice(slice: &nask_core::unified::ReadSliceResult, target: &str) {
    render_map(&slice.map);
    println!("target: {target}");
    println!("version: {}", slice.version);
    println!("--- slice ---");
    for line in &slice.lines {
        let mut row = format!("{:>6} |{}", line.number, line.text);
        if line.text_truncated {
            row.push_str(" [truncated]");
        }
        if let Some(section) = &line.section {
            let _ = write!(row, " [section: {section}]");
        }
        if line.protected {
            row.push_str(" [protected]");
        }
        print!("{row}{}", line.terminator);
    }
    let capped = slice
        .lines
        .iter()
        .filter(|line| line.text_truncated)
        .count();
    if capped > 0 {
        emit_line_truncation_note(capped);
    }
}

/// Human rendering for the numbered full view: numbered lines with
/// truncation markers, the target and version footer, and stderr notes
/// for capped lines and the line cap.
fn render_numbered(read: &nask_core::unified::UnifiedRead) {
    for line in &read.lines {
        let mut row = format!("{:>6} |{}", line.number, line.text);
        if line.text_truncated {
            row.push_str(" [truncated]");
        }
        if let Some(section) = &line.section {
            let _ = write!(row, " [section: {section}]");
        }
        if line.protected {
            row.push_str(" [protected]");
        }
        print!("{row}{}", line.terminator);
    }
    println!("target: {}", read.target.wire_name());
    println!("version: {}", read.version);
    if let Some(note) = &read.note {
        eprintln!("note: {note}");
    }
    if read.line_truncations > 0 {
        emit_line_truncation_note(read.line_truncations);
    }
    if read.truncated {
        eprintln!(
            "note: read truncated at {} of {} lines; use --range LO HI to page",
            nask_core::edit_batch::NUMBERED_READ_MAX_LINES,
            read.total_lines,
        );
    }
}

/// The per-line cap stderr note: the count of capped lines and the
/// uncapped markdown recovery.
fn emit_line_truncation_note(capped: usize) {
    eprintln!(
        "note: {capped} line(s) capped at {} chars ([truncated] marks each); use nask read --mode markdown for the uncapped canonical text",
        nask_core::edit_batch::NUMBERED_READ_MAX_LINE_CHARS,
    );
}

/// The unified edit surface arguments (single operation or JSON batch).
#[expect(
    clippy::struct_excessive_bools,
    reason = "each bool is an independent CLI flag on the shared edit grammar"
)]
struct UnifiedEditArgs<'a> {
    /// Target reference (doc id/stem/path, issue id, or plain path).
    target: &'a str,
    /// Expect-version token for the target's current bytes (`""` is
    /// absence — the transport convention; only the `search_replace`
    /// anchor-only opt-out accepts it).
    expect_version: &'a str,
    /// Operation kind name (insert | update | replace | delete |
    /// `search_replace`).
    kind: &'a str,
    /// 1-based inclusive line range (`[lo, hi]`).
    range: Option<&'a [usize]>,
    /// Root-anchored `/`-separated section path.
    section: Option<&'a str>,
    /// Replacement or insertion payload.
    content: Option<&'a str>,
    /// Unique anchor for `--kind search_replace`.
    anchor: Option<&'a str>,
    /// The `search_replace` anchor-only opt-out.
    anchor_only: bool,
    /// JSON batch source: `-` (stdin) or `@path`.
    batch: Option<&'a str>,
    /// Validate and report without writing. Delegated ops report on
    /// `elements` with no `ops` verdict; `search_replace` rejects.
    dry_run: bool,
    /// Emit typed JSON.
    json: bool,
    /// Include the resulting document text in `--json` output; the human
    /// rendering always prints the resulting text.
    include_text: bool,
}

/// `edit` (top-level): the unified versioned edit over any target.
///
/// Accepts a single operation per invocation (kind + selector +
/// content) or a JSON batch (`--batch -`/`--batch @path`) bound to the
/// target's current `expect_version` token. `--dry-run` validates
/// without writing; `--json` emits the `UnifiedEditResult` shape (the
/// MCP `edit` tool's struct) and omits the resulting document text
/// unless `--include-text` is passed, while the human rendering prints
/// the resulting text. Every operation is classified before any
/// write: both outcomes print a per-op verdict table, and a
/// rejected batch exits nonzero with one structured verdict per input
/// operation while the target stays byte-identical.
fn cmd_unified_edit(args: &UnifiedEditArgs<'_>) -> anyhow::Result<()> {
    let vault = vault_from_cwd()?;
    // `--expect-version -` reads the token from stdin (one line, trimmed)
    // — pipelines never pass tokens through argv.
    let expect_version_owned = read_expect_version(args.expect_version)?;
    let args = &UnifiedEditArgs {
        expect_version: &expect_version_owned,
        ..*args
    };
    // The prose fast-follow is routed BEFORE the single-op builder
    // (whose kind vocabulary is the coordinate splices only).
    if args.kind == "search_replace" {
        return cmd_search_replace(&vault, args);
    }
    // The opt-out is scoped to `search_replace`: on any other kind the
    // flag is a loud usage error, never a silent no-op that quietly
    // relaxes a guarded class.
    if args.anchor_only {
        anyhow::bail!(
            "--anchor-only is the search_replace opt-out only; use --kind search_replace \
             (every other operation keeps its expect-version token)"
        );
    }
    let operations = if let Some(batch) = args.batch {
        let input = resolve_content_carrier(batch)?;
        parse_edit_batch(&input)?
    } else {
        vec![single_edit_op(args)?]
    };
    let request = nask_core::unified::UnifiedEditRequest {
        target: args.target.to_string(),
        version: args.expect_version.to_string(),
        operations,
        dry_run: args.dry_run,
        // The human rendering prints the resulting text; `--json` omits
        // it unless `--include-text` opts in.
        include_text: args.include_text || !args.json,
    };
    match nask_core::unified::edit(&vault, &request) {
        Ok(result) => {
            if args.json {
                print_json(&result);
                return Ok(());
            }
            // The delta warnings render in the frozen format; the
            // separator-shape advisories keep their free-text line (the
            // result fields carry both on the JSON surface).
            for warning in &result.warnings {
                print_warning(warning);
            }
            for advisory in &result.advisories {
                eprintln!("warning: {advisory}");
            }
            print_verdict_rows(&result.ops, &mut std::io::stdout());
            println!(
                "{} ({}) version: {}",
                if args.dry_run {
                    "would apply"
                } else {
                    "applied"
                },
                if result.changed {
                    "changed"
                } else {
                    "unchanged"
                },
                result.version
            );
            if result.changed
                && let Some(text) = &result.text
            {
                println!("text:\n{text}");
            }
            Ok(())
        }
        // A rejected batch is diagnostic only — the target is
        // byte-identical, and every operation gets its structured
        // verdict (typed JSON through --json, a table otherwise).
        Err(nask_core::unified::UnifiedEditError::Rejected(rejection)) => {
            if args.json {
                print_json(&rejection);
            } else {
                print_verdict_rows(&rejection.ops, &mut std::io::stderr());
                eprintln!("{}", rejection.error);
            }
            std::process::exit(nask::EXIT_ERROR);
        }
        Err(error) => {
            // Loud, actionable errors: the batch and line errors carry
            // the specifics (stale disk content, output validation).
            // --json consumers get the SAME `{applied, error, ...}`
            // envelope the MCP family emits — --json output never fails
            // to parse. A typed precondition contributes the CURRENT
            // token. A committed-but-incomplete move reports its partial
            // effect instead: `applied: false` would be a lie.
            if args.json {
                match partial_move_of(&error) {
                    Some(partial) => print_json(&partial.report()),
                    None => print_json(&residual_rejection(&error)),
                }
            } else {
                eprintln!("Error: {error}");
            }
            std::process::exit(nask::EXIT_ERROR);
        }
    }
}

/// The `search_replace` routing tail of [`cmd_unified_edit`]: the prose
/// fast-follow applies through the single-op line seam, under the
/// token-bound default or the `--anchor-only` opt-out. The same text
/// policy applies: `--json` omits the resulting text unless
/// `--include-text` is passed, while the human rendering prints it.
/// `--dry-run` is rejected loudly there with the op-0 rejection envelope.
fn cmd_search_replace(vault: &crate::Vault, args: &UnifiedEditArgs<'_>) -> anyhow::Result<()> {
    // `search_replace` is anchor-only by construction: a selector would be
    // silently ignored, so it is argv over-acceptance — reject it loudly
    // rather than let a caller believe it took effect.
    if args.range.is_some() || args.section.is_some() {
        anyhow::bail!(
            "--range/--section do not apply to --kind search_replace; the anchor alone governs \
             the match (drop the selector)"
        );
    }
    let anchor = args.anchor.ok_or_else(|| {
        anyhow::anyhow!("--kind search_replace needs --anchor (the unique string to find)")
    })?;
    let content = args.content.ok_or_else(|| {
        anyhow::anyhow!("--kind search_replace needs --content (the replacement)")
    })?;
    let content = resolve_content_carrier(content)?;
    render_search_replace(vault, args, anchor, &content);
    Ok(())
}

/// The typed precondition outcome carried by a unified-edit error,
/// wherever the per-domain folds put it.
const fn precondition_of(
    error: &nask_core::unified::UnifiedEditError,
) -> Option<&nask_core::mutation::PreconditionError> {
    use nask_core::unified::UnifiedEditError as E;
    match error {
        E::Precondition(precondition) => Some(precondition),
        _ => None,
    }
}

/// The committed-but-incomplete move carried by a unified-edit error, when
/// the error is one.
fn partial_move_of(
    error: &nask_core::unified::UnifiedEditError,
) -> Option<&nask_core::doc::PartialMove> {
    match error {
        nask_core::unified::UnifiedEditError::Docs(nask_core::doc::DocError::PartialMove(
            partial,
        )) => Some(partial),
        _ => None,
    }
}

/// The `--json` residual envelope: the error text plus the typed
/// precondition's CURRENT token when the error carries one.
fn residual_rejection(
    error: &nask_core::unified::UnifiedEditError,
) -> nask_core::unified::UnifiedEditRejection {
    let version = precondition_of(error)
        .and_then(|precondition| precondition.current())
        .map(std::string::ToString::to_string);
    nask_core::unified::UnifiedEditRejection {
        applied: false,
        error: error.to_string(),
        ops: Vec::new(),
        version,
        class: precondition_of(error).map(|precondition| precondition.class().to_string()),
    }
}

/// Render the `--kind search_replace` outcome: the same
/// report shape as any edit — verdicts, applied/changed/`expect_version`, the
/// verification fields, and the resulting text under the caller's text
/// policy (`--json` omits it unless `--include-text` is passed; the
/// human rendering prints it). With the `--anchor-only` opt-out the call
/// routes to the anchor-only seam: no token means the live unique anchor
/// is the freshness carrier; a supplied token is still enforced. Under
/// `--dry-run` the core seam rejects loudly with the op-0 envelope
/// carrying the current version.
fn render_search_replace(
    vault: &crate::Vault,
    args: &UnifiedEditArgs<'_>,
    anchor: &str,
    content: &str,
) {
    let target = args.target;
    let expect_version = args.expect_version;
    let anchor_only = args.anchor_only;
    let dry_run = args.dry_run;
    let json = args.json;
    let include_text = args.include_text || !json;
    let outcome = if anchor_only {
        nask_core::unified::search_replace_anchor_only_with_text_policy(
            vault,
            target,
            expect_version,
            anchor,
            content,
            dry_run,
            include_text,
        )
    } else {
        nask_core::unified::search_replace_with_text_policy(
            vault,
            target,
            expect_version,
            anchor,
            content,
            dry_run,
            include_text,
        )
    };
    match outcome {
        Ok(result) => {
            if json {
                print_json(&result);
                return;
            }
            print_verdict_rows(&result.ops, &mut std::io::stdout());
            println!(
                "applied ({}) version: {}",
                if result.changed {
                    "changed"
                } else {
                    "unchanged"
                },
                result.version
            );
            println!(
                "reparse: {} | lint: {} new | links: {} resolved, {} broken",
                if result.reparse_ok { "ok" } else { "failed" },
                result.new_lint_findings,
                result.links_resolved,
                result.links_broken
            );
            if result.changed
                && let Some(text) = &result.text
            {
                println!("text:\n{text}");
            }
        }
        Err(nask_core::unified::UnifiedEditError::Rejected(rejection)) => {
            if json {
                print_json(&rejection);
            } else {
                print_verdict_rows(&rejection.ops, &mut std::io::stderr());
                eprintln!("{}", rejection.error);
            }
            std::process::exit(nask::EXIT_ERROR);
        }
        Err(error) => {
            if json {
                print_json(&residual_rejection(&error));
            } else {
                eprintln!("Error: {error}");
            }
            std::process::exit(nask::EXIT_ERROR);
        }
    }
}

/// Print the per-operation verdict table: one row per op in
/// input order; failing rows carry their reason and recovery suggestion.
fn print_verdict_rows(ops: &[nask_core::edit_batch::OpVerdict], out: &mut dyn std::io::Write) {
    for verdict in ops {
        let kind = match verdict.kind {
            nask_core::edit_batch::EditKind::Insert => "insert",
            nask_core::edit_batch::EditKind::Update => "update",
            nask_core::edit_batch::EditKind::Replace => "replace",
            nask_core::edit_batch::EditKind::Delete => "delete",
        };
        if verdict.ok {
            writeln!(out, "op {:>3} {:<7} ok", verdict.op, kind).unwrap_or_else(|error| {
                eprintln!("nask: cannot write verdict table: {error}");
                std::process::exit(141);
            });
        } else {
            writeln!(
                out,
                "op {:>3} {:<7} FAILED: {}",
                verdict.op,
                kind,
                verdict.reason.as_deref().unwrap_or("unknown failure")
            )
            .unwrap_or_else(|error| {
                eprintln!("nask: cannot write verdict table: {error}");
                std::process::exit(141);
            });
            if let Some(suggestion) = &verdict.suggestion {
                writeln!(out, "                      suggestion: {suggestion}").unwrap_or_else(
                    |error| {
                        eprintln!("nask: cannot write verdict table: {error}");
                        std::process::exit(141);
                    },
                );
            }
        }
    }
}

/// Build the single-operation form from the flag-based arguments.
fn single_edit_op(args: &UnifiedEditArgs<'_>) -> anyhow::Result<nask_core::unified::UnifiedEditOp> {
    let kind = match args.kind {
        "insert" => nask_core::unified::UnifiedEditKind::Insert,
        "update" => nask_core::unified::UnifiedEditKind::Update,
        "replace" => nask_core::unified::UnifiedEditKind::Replace,
        "delete" => nask_core::unified::UnifiedEditKind::Delete,
        other => {
            eprintln!(
                "Error: unknown edit kind {other:?}; expected insert, update, replace, delete, or search_replace"
            );
            std::process::exit(nask::EXIT_ERROR);
        }
    };
    let text = match args.content {
        None => String::new(),
        Some(value) => resolve_content_carrier(value)?,
    };
    if let Some(section) = args.section {
        let path = parse_section_path(section);
        Ok(nask_core::unified::UnifiedEditOp {
            kind,
            text,
            range: None,
            section: Some(path),
        })
    } else if let Some(range) = args.range {
        Ok(nask_core::unified::UnifiedEditOp {
            kind,
            text,
            range: Some((range[0], range[1])),
            section: None,
        })
    } else {
        eprintln!("Error: an edit operation needs --range LO HI or --section PATH");
        std::process::exit(nask::EXIT_ERROR);
    }
}

/// Parse a JSON operation batch (the MCP `edit` tool's `operations`
/// array shape): each element carries `kind`, `range` (`[lo, hi]`) or
/// `section` (a path array), and `text`. Unknown keys and malformed
/// shapes are loud errors.
fn parse_edit_batch(input: &str) -> anyhow::Result<Vec<nask_core::unified::UnifiedEditOp>> {
    let json: serde_json::Value = serde_json::from_str(input)
        .map_err(|error| anyhow::anyhow!("invalid edit batch JSON: {error}"))?;
    let arr = json
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("edit batch must be a JSON array of operations"))?;
    let mut operations = Vec::with_capacity(arr.len());
    for (index, element) in arr.iter().enumerate() {
        operations.push(parse_edit_batch_op(index, element)?);
    }
    Ok(operations)
}

/// Parse one element of an edit batch.
fn parse_edit_batch_op(
    index: usize,
    element: &serde_json::Value,
) -> anyhow::Result<nask_core::unified::UnifiedEditOp> {
    let object = element
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("edit batch element {index} must be an object"))?;
    let kind = object
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("edit batch element {index} needs a string kind"))?;
    let kind = match kind {
        "insert" => nask_core::unified::UnifiedEditKind::Insert,
        "update" => nask_core::unified::UnifiedEditKind::Update,
        "replace" => nask_core::unified::UnifiedEditKind::Replace,
        "delete" => nask_core::unified::UnifiedEditKind::Delete,
        other => {
            return Err(anyhow::anyhow!(
                "edit batch element {index}: unknown edit kind {other:?}; expected insert, update, replace, delete, or search_replace"
            ));
        }
    };
    let text = object
        .get("text")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    let range = match object.get("range").and_then(serde_json::Value::as_array) {
        Some(range) => {
            let lo = range
                .first()
                .and_then(serde_json::Value::as_u64)
                .ok_or_else(|| {
                    anyhow::anyhow!("edit batch element {index}: range needs [lo, hi]")
                })?;
            let hi = range
                .get(1)
                .and_then(serde_json::Value::as_u64)
                .ok_or_else(|| {
                    anyhow::anyhow!("edit batch element {index}: range needs [lo, hi]")
                })?;
            let lo = usize::try_from(lo)
                .map_err(|_| anyhow::anyhow!("edit batch element {index}: range lo too large"))?;
            let hi = usize::try_from(hi)
                .map_err(|_| anyhow::anyhow!("edit batch element {index}: range hi too large"))?;
            Some((lo, hi))
        }
        None => None,
    };
    let section = match object.get("section").and_then(serde_json::Value::as_array) {
        Some(path) => {
            let mut segments = Vec::with_capacity(path.len());
            for segment in path {
                segments.push(segment.as_str().map(str::to_string).ok_or_else(|| {
                    anyhow::anyhow!(
                        "edit batch element {index}: section path segments must be strings"
                    )
                })?);
            }
            Some(segments)
        }
        None => None,
    };
    Ok(nask_core::unified::UnifiedEditOp {
        kind,
        text,
        range,
        section,
    })
}

/// `nask vault ...`: the umbrella dispatch (info, overview, index, lint,
/// validate).
fn cmd_vault(command: VaultCommands) -> anyhow::Result<()> {
    match command {
        VaultCommands::Info => cmd_vault_info(),
        VaultCommands::Overview => cmd_vault_overview(),
        VaultCommands::Index { command } => match command {
            VaultIndexCommands::Status => cmd_vault_index_status(),
            VaultIndexCommands::Rebuild { json } => cmd_reindex(json),
        },
        VaultCommands::Archive { command } => cmd_vault_archive(command),
        VaultCommands::Lint { paths, json } => cmd_lint(&paths, json),
        VaultCommands::Fmt {
            paths,
            check,
            diff,
            dry_run,
            rules,
            no_exclude,
            json,
        } => {
            let options = fmt::FmtOptions {
                check: check || dry_run || diff,
                rules,
                no_exclude,
                keep_text: diff,
            };
            cmd_fmt(&paths, &options, json)
        }
        VaultCommands::Validate {
            paths,
            json,
            findings_only,
            schema_only,
        } => cmd_validate(&paths, json, findings_only, schema_only),
        VaultCommands::Doctor { json, command } => cmd_vault_doctor(json, command),
        VaultCommands::Resources { command } => match command {
            VaultResourcesCommands::List { json } => cmd_vault_resources_list(json),
        },
    }
}

/// `vault resources list`: the served resource listing, composed from
/// the same single-source assembly the protocol's `resources/list`
/// channel serves (`nask_core::resources::resource_listing`) — the
/// CLI-only porcelain for the listing half of the resources family.
/// Prints `uri  title  mimeType` rows and a summary; `--json` emits the
/// entries with their audience and priority.
fn cmd_vault_resources_list(json: bool) -> anyhow::Result<()> {
    let vault = vault_from_cwd()?;
    let entries = resources::resource_listing(&vault)
        .map_err(|error| anyhow::anyhow!("templates: {error}"))?;
    let result = ResourcesListResult {
        count: entries.len(),
        entries: entries
            .into_iter()
            .map(|entry| ResourcesListEntry {
                audience: entry
                    .audience_roles()
                    .map(|roles| roles.into_iter().map(str::to_string).collect()),
                priority: entry.scaled_priority(),
                uri: entry.uri,
                name: entry.name,
                title: entry.title,
                mime_type: entry.mime_type.to_string(),
                description: entry.description,
            })
            .collect(),
    };
    if json {
        print_json(&result);
    } else {
        for entry in &result.entries {
            println!("{}  {}  {}", entry.uri, entry.title, entry.mime_type);
        }
        println!("resources: {} entry(ies)", result.count);
    }
    Ok(())
}

/// The `vault resources list` result (`--json`).
#[derive(serde::Serialize)]
struct ResourcesListResult {
    /// The number of listing entries (equals `entries.len()`).
    count: usize,
    /// The listing entries in served order.
    entries: Vec<ResourcesListEntry>,
}

/// One `vault resources list` entry.
#[derive(serde::Serialize)]
struct ResourcesListEntry {
    /// The served URI.
    uri: String,
    /// The programmatic name.
    name: String,
    /// The display title.
    title: String,
    /// The MIME type of the served bytes.
    mime_type: String,
    /// The listing description.
    description: String,
    /// The page's audience as role strings (`user`/`assistant`); absent
    /// for the schema and template entries.
    audience: Option<Vec<String>>,
    /// The registry order key scaled into `0.0..=1.0` (lower key,
    /// stronger suggestion); absent for the schema and template entries.
    priority: Option<f32>,
}

/// `vault info`: vault facts (root, doc/issue counts, blocks mode,
/// auto-index toggle, index staleness, effective workflow, and the closed
/// archive's size-and-bound block) — the CLI counterpart of the MCP
/// `vault_info` tool, mirroring its field names so scripts can treat both
/// as one surface (parity by construction). The staleness hint names the
/// explicit `nask vault index rebuild` verb.
fn cmd_vault_info() -> anyhow::Result<()> {
    let vault = vault_from_cwd()?;
    let blocks_mode = vault
        .lint_blocks_mode()
        .map_err(|error| anyhow::anyhow!("nask.yaml: {error}"))?;
    let index_auto = vault
        .index_auto()
        .map_err(|error| anyhow::anyhow!("nask.yaml: {error}"))?;
    let workflow = nask_core::workflow::EffectiveWorkflow::derive(
        &vault
            .status_machine()
            .map_err(|error| anyhow::anyhow!("nask.yaml: {error}"))?,
        &vault
            .type_machine()
            .map_err(|error| anyhow::anyhow!("nask.yaml: {error}"))?,
    );
    let freshness = reindex::freshness(&vault);
    let index_stale = freshness != reindex::IndexFreshness::Fresh;
    let index_hint = reindex::reindex_hint(freshness).map(str::to_string);
    let counts = nask_core::vault::vault_counts(&vault)?;
    let archive_config = vault
        .archive_config()
        .map_err(|error| anyhow::anyhow!("nask.yaml: {error}"))?;
    let archive_observability =
        archive::archive_observability(&vault, &archive_config, counts.issue_count())?;
    let archive_info = ArchiveInfo::from_observability(&vault, &archive_observability);
    println!("root: {}", vault.root.display());
    println!("docs: {}", counts.doc_count());
    println!("managed_doc_count: {}", counts.managed_doc_count());
    println!("issues: {}", counts.issue_count());
    println!(
        "blocks_mode: {}",
        match blocks_mode {
            nask_core::lint_block::BlockParserMode::Strict => "strict",
            nask_core::lint_block::BlockParserMode::Heuristic => "heuristic",
        }
    );
    println!("index_auto: {index_auto}");
    println!("index_stale: {index_stale}");
    if let Some(hint) = &index_hint {
        println!("index_hint: {hint}");
    }
    // The effective workflow half: the status machine and
    // issue type map the vault enforces — the same derivation the MCP
    // `vault_info` payload serves.
    println!("workflow_fsm: {}", workflow.status_machine.fsm);
    println!(
        "workflow_statuses: {}",
        workflow.status_machine.statuses.join(", ")
    );
    println!(
        "workflow_close_from: {}",
        workflow.status_machine.close_sources.join(", ")
    );
    println!(
        "issue_types: {}",
        workflow
            .issue_types
            .iter()
            .map(|issue_type| issue_type.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    render_archive_block(&archive_info);
    Ok(())
}

/// Render the closed archive's size-and-bound block shared by `vault info`
/// and `vault archive list --summary` as `key: value` lines mirroring the
/// `ArchiveInfo` field names; every closed-archive line carries the
/// `archive_closed_` prefix so the block cannot be read as the listed
/// scope's totals.
fn render_archive_block(archive: &ArchiveInfo) {
    println!("archive_markdown_issues: {}", archive.markdown_issues);
    println!("archive_closed_records: {}", archive.records);
    if !archive.records_by_status.is_empty() {
        println!(
            "archive_closed_records_by_status: {}",
            archive
                .records_by_status
                .iter()
                .map(|row| format!("{}={}", row.status, row.records))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    println!("archive_closed_bound_bytes: {}", archive.bound_bytes);
    println!(
        "archive_closed_rotation_enabled: {}",
        archive.rotation_enabled
    );
    println!("archive_closed_seal_count: {}", archive.seal_count);
    println!("archive_closed_residue_count: {}", archive.residue_count);
    if !archive.residue_statuses.is_empty() {
        println!(
            "archive_closed_residue_statuses: {}",
            archive.residue_statuses.join(", ")
        );
    }
    for log in &archive.logs {
        println!(
            "archive_closed_log: {}: {} bytes, current {} bytes, {} segment(s), \
             over_bound={}, residue={}",
            log.current,
            log.bytes,
            log.current_bytes,
            log.segments.len(),
            log.over_bound,
            log.residue
        );
        for segment in &log.segments {
            println!(
                "archive_closed_segment: {}: {} bytes, bound {}, over_bound={}",
                segment.path, segment.bytes, archive.bound_bytes, segment.over_bound
            );
        }
    }
}

/// `vault index status`: report the derived-index state — built with the
/// document count, or the shared staleness hint naming the rebuild
/// command. A CLI-only rendering leaf over the same state the
/// `vault_info` tool reports.
fn cmd_vault_index_status() -> anyhow::Result<()> {
    let vault = vault_from_cwd()?;
    match reindex::freshness(&vault) {
        reindex::IndexFreshness::Fresh => {
            let documents = index::Index::open(&vault)?.map_or(0, |index| index.doc_count());
            println!("index: built ({documents} docs)");
        }
        not_fresh => {
            if let Some(hint) = reindex::reindex_hint(not_fresh) {
                println!("{hint}");
            }
        }
    }
    Ok(())
}

/// `vault-overview`: the deterministic global-sensemaking
/// read — doc-type counts, issue-status distribution, archive and
/// orphan/dangling totals, top linked clusters, and the link-integrity
/// summary. Bounded payloads with explicit truncation flags; the
/// counts ARE the summary (no LLM).
fn cmd_vault_overview() -> anyhow::Result<()> {
    let vault = vault_from_cwd()?;
    let overview = nask_core::graph::vault_overview(&vault)?;
    render_overview(&overview);
    Ok(())
}

/// `resource get`: fetch one served nask:// resource and print its body
/// — the 1:1 CLI counterpart of the MCP `resource_get` tool.
/// Both frontends compose the same single-source read dispatch in core
/// (`nask_core::resources::read_resource_uri`), so the bytes match
/// resources/read exactly. Porcelain: prints the raw body; `--json`
/// emits the shared `ResourceGetResult` DTO. An unknown URI is a loud
/// error naming the valid families.
fn cmd_resource(command: ResourceCommands) -> anyhow::Result<()> {
    let ResourceCommands::Get { uri, json } = command;
    let vault = vault_from_cwd()?;
    // Forgiving porcelain: accept the bare suffix (`guide`,
    // `template/docs/adr`) as well as the full `nask://` URI.
    let normalized = if uri.starts_with("nask://") {
        uri
    } else {
        format!("nask://{uri}")
    };
    let (content, caching) = resources::read_resource_uri(&vault, &normalized)
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    if json {
        // CLI always carries the caching hints (it speaks current
        // semantics; there is no protocol negotiation to gate on).
        let result = ResourceGetResult {
            uri: normalized,
            content,
            ttl_ms: Some(caching.ttl_ms()),
            cache_scope: Some(caching.cache_scope().to_string()),
        };
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        // Byte-exact body — print! (not println!) preserves the exact
        // bytes resources/read serves, including the trailing newline.
        print!("{content}");
    }
    Ok(())
}

/// `doc toc`: compute the auto `## Table of Contents` of a doc — the
/// heading entries (levels 2-6, GFM anchors) and the rendered TOC block
/// exactly as `doc_sections: <type>.toc: true` would write it. Prints
/// the rendered block by default; `--json` prints the entries, the
/// block, and whether the doc already carries the section. Read-only:
/// nothing is written.
fn cmd_doc_toc(id: &str, json: bool) -> anyhow::Result<()> {
    let vault = vault_from_cwd()?;
    let doc = doc::read_doc(&vault, id)?;
    let body = &doc.doc.body;
    let entries = heading::toc_entries(body);
    let block = heading::render_toc(body);
    let present = parse::flat_headings(body).iter().any(|heading| {
        heading.level == 2
            && heading
                .title
                .eq_ignore_ascii_case(nask_core::heading::TOC_HEADING)
    });
    if json {
        print_json(&DocTocResult {
            id: doc::reported_id(&vault, &doc),
            entries: entries
                .into_iter()
                .map(|entry| DocTocEntry {
                    level: entry.level,
                    title: entry.title,
                    anchor: entry.anchor,
                })
                .collect(),
            block,
            present,
            // Loud guidance when the auto-TOC toggle is
            // off. The note text lives ONCE in
            // `heading::toc_missing_note` — same source as
            // the MCP read tool's toc view, never hand-duplicated.
            note: if present {
                String::new()
            } else {
                nask_core::heading::toc_missing_note(&doc::reported_type(&vault, &doc))
            },
            // SHA-256 of the doc's current bytes; thread this into a
            // subsequent mutating call (e.g. the `edit` line ops).
            version: doc.version(),
        });
    } else {
        print!("{block}");
        // Print the SHA-256 token so a human or scraper can pipe it
        // into a subsequent mutating call.
        println!("version: {}", doc.version());
    }
    Ok(())
}

/// Run one `doc line` operation through the unified surface, handling
/// an anchor-resolution failure with its structured suggestions.
/// The anchor/line syntax is resolved against the snapshot
/// FIRST — the same typed preflight the `edit` tool's line ops run — so
/// an anchor miss/ambiguity surfaces the suggestion payload instead of
/// the opaque batch rejection: text mode prints the rich error line
/// (the closest lines with similarity scores plus the recovery action —
/// "re-read the doc … or pass --line N"), `--json` prints the typed
/// [`nask_core::line_edit::EditFailureSuggestion`] shape (failed op +
/// expected region + scored candidates + next action — the same JSON
/// payload the MCP tools return on failure). Both exit 2 (the error
/// class); the target stays byte-identical. The stale-expect_version gate
/// precedes resolution, so suggestions never run behind a
/// stale token.
/// Suggestions are advisory only — nothing fuzzy is applied. Every
/// other error propagates.
fn run_doc_line_edit(
    vault: &nask_core::vault::Vault,
    id: &str,
    expect_version: &str,
    anchor: Option<&str>,
    line: Option<usize>,
    op: nask_core::unified::LineEditOp,
    json: bool,
) -> anyhow::Result<nask_core::unified::UnifiedEditResult> {
    let target = nask_core::target::resolve(vault, id)?;
    let snapshot = nask_core::edit_batch::Snapshot::read(vault, &target)?;
    // `--expect-version -` reads the token from stdin.
    let expect_version = read_expect_version(expect_version)?;
    // The ANCHORED insert class is relaxed — an absent token must
    // reach the class-aware seam (`line_edit_seam` mints the
    // internal in-call CAS token), so the eager mandatory gate is
    // SKIPPED for exactly that form. A supplied token still validates
    // here first (stale-before-anchor ordering), and the line-number /
    // replace / remove classes keep the eager typed rejection.
    let anchored_tokenless = expect_version.is_empty() && op.insert_anchored();
    if !anchored_tokenless {
        nask_core::unified::validate_version(&snapshot, &expect_version)?;
    }
    if let Err(line_error) =
        nask_core::line_edit::resolve_line_tolerant(snapshot.text(), anchor, line)
        && line_error.is_anchor_failure()
    {
        if json {
            match line_error.edit_failure_suggestion(line_operation_name(&op)) {
                Some(suggestion) => print_json(&suggestion),
                None => eprintln!("Error: {line_error}"),
            }
        } else {
            eprintln!("Error: {line_error}");
        }
        std::process::exit(nask::EXIT_ERROR);
    }
    Ok(nask_core::unified::line_edit_with_op(
        vault,
        id,
        &expect_version,
        op,
    )?)
}

/// The failed-operation name of a legacy line edit (the failure payload's
/// `operation` field).
const fn line_operation_name(op: &nask_core::unified::LineEditOp) -> &'static str {
    match op.kind {
        nask_core::unified::LineEditKind::Insert { .. } => "insert",
        nask_core::unified::LineEditKind::Replace { .. } => "replace",
        nask_core::unified::LineEditKind::Remove { .. } => "remove",
    }
}

/// `doc line`: context-anchored line edits (insert, replace, remove).
/// The target line is resolved by a unique anchor substring or a
/// 1-based line number (both may be given; they must agree); ambiguity
/// and not-found are loud errors. Only the target line changes — the
/// rest of the document is byte-identical — and the canonical write
/// path recomputes the auto fields (plus the config-gated
/// TOC/numbering toggles).
#[expect(
    clippy::too_many_lines,
    reason = "one match arm per line verb keeps the porcelain dispatch auditable"
)]
fn cmd_doc_line(command: DocLineCommands) -> anyhow::Result<()> {
    match command {
        // The unified surface resolves the anchor/line syntax through
        // the deterministic tolerant cascade (exact →
        // whitespace-normalized → bounded similarity) and the result
        // carries the match class, similarity, `verify_hint`, and the
        // re-parse/lint `verify` findings — `--json` emits the same
        // `UnifiedEditResult` shape the unified `edit` line ops surface.
        DocLineCommands::Insert { params, json } => {
            let P::DocLineInsertParams {
                id,
                expect_version,
                op,
            } = params;
            let nask_core::element_ops::LineInsertOp {
                anchor,
                line,
                content,
                before,
            } = op;
            let vault = vault_from_cwd()?;
            let content = read_codeblock_content(&content)?;
            // Wrapper over the unified line-edit surface: the
            // anchor/line syntax resolves against the snapshot and
            // routes through the protected-range-aware batch machinery —
            // a managed History entry or managed frontmatter field
            // addressed by line is rejected loudly. The caller-provided
            // expect_version binds the operation to the target's current
            // bytes. The CLI payload desugars through the SAME struct
            // the `edit` tool's `line_insert` op carries.
            let op = nask_core::unified::LineEditOp::from(nask_core::element_ops::LineInsertOp {
                anchor: anchor.clone(),
                line,
                content,
                before,
            });
            let result = run_doc_line_edit(
                &vault,
                &id,
                expect_version.as_deref().unwrap_or(""),
                anchor.as_deref(),
                line,
                op,
                json,
            )?;
            if json {
                print_json(&result);
                return Ok(());
            }
            println!(
                "inserted line(s) {}",
                if before { "before" } else { "after" }
            );
            println!("version: {}", result.version);
            Ok(())
        }
        DocLineCommands::Replace { params, json } => {
            let P::DocLineReplaceParams {
                id,
                expect_version,
                op,
            } = params;
            let nask_core::element_ops::LineReplaceOp {
                anchor,
                line,
                content,
            } = op;
            let vault = vault_from_cwd()?;
            let content = read_codeblock_content(&content)?;
            let op = nask_core::unified::LineEditOp::from(nask_core::element_ops::LineReplaceOp {
                anchor: anchor.clone(),
                line,
                content,
            });
            let result = run_doc_line_edit(
                &vault,
                &id,
                &expect_version,
                anchor.as_deref(),
                line,
                op,
                json,
            )?;
            if json {
                print_json(&result);
                return Ok(());
            }
            println!("replaced line");
            println!("version: {}", result.version);
            Ok(())
        }
        DocLineCommands::Remove { params, json } => {
            let P::DocLineRemoveParams {
                id,
                expect_version,
                op,
            } = params;
            let nask_core::element_ops::LineRemoveOp { anchor, line } = op;
            let vault = vault_from_cwd()?;
            let op = nask_core::unified::LineEditOp::from(nask_core::element_ops::LineRemoveOp {
                anchor: anchor.clone(),
                line,
            });
            let result = run_doc_line_edit(
                &vault,
                &id,
                &expect_version,
                anchor.as_deref(),
                line,
                op,
                json,
            )?;
            if json {
                print_json(&result);
                return Ok(());
            }
            println!("removed line");
            println!("version: {}", result.version);
            Ok(())
        }
    }
}

/// `doc links`: the wikilink graph around one doc — its forward links
/// (resolved node paths), backlinks (nodes linking to it), orphan status
/// (no links at all), and its dangling links (targets that resolve to no
/// node, as written).
///
/// Exit codes follow the query convention: 0 = links found, 1 = no links
/// (the doc is an orphan) or no such doc, 2 = error. The report is still
/// printed in the no-links case — scripts distinguish orphan from
/// missing doc via the JSON fields (`orphans: true` vs no output).
fn cmd_doc_links(id: &str, json: bool) -> anyhow::Result<()> {
    let vault = vault_from_cwd()?;
    // A missing doc is the links family's clean negative (exit 1); every
    // other resolution failure — an ambiguous stem, a reference that
    // names an issue — is an error and must reach the user intact.
    let doc = match doc::read_doc(&vault, id) {
        Ok(doc) => doc,
        Err(doc::DocError::NotFound(_)) => {
            eprintln!("doc {id}: not found");
            std::process::exit(nask::EXIT_NEGATIVE);
        }
        Err(error) => return Err(error.into()),
    };
    // Read surface: the policy-governed graph cache serves this —
    // unchanged vaults skip the re-scan + re-parse.
    let graph = match graph::build_vault_graph_cached(&vault) {
        Ok(cached) => cached.graph,
        Err(error) => {
            eprintln!("Error: {error}");
            std::process::exit(nask::EXIT_ERROR);
        }
    };
    let path = nask_core::graph::vault_relative_path(&vault, &doc.path);
    let forward = graph.forward_links(&path);
    let backlinks = graph.backlinks(&path);
    let dangling = graph.dangling_links(&path);
    let orphans = graph.is_orphan(&path);
    let report = DocLinksResult {
        id: doc::reported_id(&vault, &doc),
        // frontmatter title → first H1 → file stem, the same fallback
        // the graph nodes use — a title-less doc never renders an empty
        // label.
        title: doc::display_title(&doc),
        forward,
        backlinks,
        orphans,
        dangling,
        // Every doc-scoped view serves the expect_version token.
        version: doc.version(),
    };
    if json {
        print_json(&report);
    } else {
        print_doc_links_table(&report);
    }
    // "No links" (orphan) exits 1 — distinguishable from a missing doc
    // (also 1) via the printed report.
    if report.orphans {
        std::process::exit(nask::EXIT_NEGATIVE);
    }
    Ok(())
}

/// Render the `doc links` human table: id, title, then the three link
/// lists (one entry per line, `(none)` when empty) and the orphan flag.
fn print_doc_links_table(report: &DocLinksResult) {
    println!("id: {}", report.id.as_deref().unwrap_or("-"));
    println!("title: {}", report.title);
    print_link_list("forward", &report.forward);
    print_link_list("backlinks", &report.backlinks);
    println!("orphans: {}", report.orphans);
    print_link_list("dangling", &report.dangling);
    if report.orphans {
        println!("(no links)");
    }
}

/// One labeled list in the `doc links` table: `label:` followed by each
/// entry on its own line, or `(none)` when empty.
fn print_link_list(label: &str, entries: &[String]) {
    if entries.is_empty() {
        println!("{label}: (none)");
        return;
    }
    println!("{label}:");
    for entry in entries {
        println!("  {entry}");
    }
}

/// `doc edit`: open the doc in `$EDITOR`, then re-validate it against the
/// schema and refresh the auto fields (`updated`; `content_hash`/
/// `word_count` are gone — git-native integrity) when the content
/// (body) changed — the canonical write path, so a content
/// change appends the auto `## History` entry and re-stamps `updated` from
/// the same stamp, while a frontmatter-only edit moves neither. A no-op
/// edit (unchanged file) touches nothing.
fn cmd_doc_edit(vault: &Vault, id: &str) -> anyhow::Result<()> {
    let doc = doc::read_doc(vault, id)?;
    let path = doc.path;
    if edit_file(vault, &path)? {
        // Re-validate: the edited doc must still parse and satisfy the
        // vault schema (type inferred from frontmatter or the directory).
        let schema = doc::load_schema(vault)?;
        validate_file(vault, &schema, &path).map_err(|report| anyhow::anyhow!("{report}"))?;
        // The canonical writer re-reads the file, appends the auto
        // history entry when the body changed, and re-stamps `updated`
        // from the same stamp; a frontmatter-only edit moves neither.
        let text = fs::read_to_string(&path).map_err(|error| {
            anyhow::anyhow!(
                "{}: io error: {error}",
                nask_core::graph::vault_relative_path(vault, &path)
            )
        })?;
        let written = doc::write_doc_text(vault, id, &text)?;
        // Warn-only lint surfacing: findings are returned to the agent on
        // stderr, never blocking the save.
        warn_lint_findings(vault, &written.path);
        println!("{}", nask_core::graph::vault_relative_path(vault, &path));
    } else {
        println!(
            "{}: unchanged",
            nask_core::graph::vault_relative_path(vault, &path)
        );
    }
    Ok(())
}

fn cmd_doc_create(
    doc_type: &str,
    title: &str,
    category: Option<&str>,
    body_file: Option<&str>,
    destination: Option<&str>,
    fields: &[String],
) -> anyhow::Result<()> {
    let vault = vault_from_cwd()?;
    let body_override = match body_file {
        None => None,
        Some("-") => {
            let mut buffer = String::new();
            std::io::stdin().read_to_string(&mut buffer)?;
            Some(buffer)
        }
        Some(path) => Some(read_body_file(path)?),
    };
    let fields = parse_field_args(fields)?;
    let annotations = tool_annotations_for_cli();
    let created = match doc::create_doc_with_destination(
        &vault,
        doc_type,
        title,
        body_override.as_deref(),
        category,
        &fields,
        destination,
        &annotations,
    ) {
        Ok(created) => created,
        // Doc-create errors are self-contained messages (an unknown doc
        // type lists every valid type). Bubbling them up the anyhow
        // chain prints each message twice — once as the top-level error
        // and again verbatim under `Caused by:` (the DocError wrappers
        // embed their source's Display). Print the root message once and
        // exit 2 (the error class).
        Err(error) => {
            eprintln!("Error: {error}");
            std::process::exit(nask::EXIT_ERROR);
        }
    };
    println!(
        "{}",
        nask_core::graph::vault_relative_path(&vault, &created.doc.path)
    );
    match created.route {
        doc::ImportRoute::Register => println!(
            "registered ./{} (route: {}, type: {})",
            created.key,
            created.route.as_str(),
            created.declared_type.as_deref().unwrap_or_default()
        ),
        doc::ImportRoute::Frontmatter => {
            println!("key: {} (route: {})", created.key, created.route.as_str());
        }
    }
    if let Some(collision) = &created.collision {
        print_stem_collision(collision);
    }
    if let Some(reason) = &created.collision_error {
        println!("  collision report unavailable: {reason}");
    }
    // Warn-only lint surfacing: conformance findings (SECTIONS /
    // FRONTMATTER) are RETURNED to the agent on stderr, never blocking
    // the create.
    warn_lint_findings(&vault, &created.doc.path);
    Ok(())
}

/// `doc comment add|list`: the threaded, append-only `## Comments`
/// section. `add` resolves the author through the git-identity chain
/// (`NASK_ACTOR` → vault `author:` → git identity — never the OS user)
/// and errors loudly when nothing resolves; `--reply-to` nests a reply
/// under an existing top-level comment. The doc is written through the
/// canonical path (auto fields + auto History entry recomputed).
fn cmd_doc_comment(command: DocCommentCommands) -> anyhow::Result<()> {
    match command {
        DocCommentCommands::Add { params } => {
            let P::DocCommentAddParams {
                id,
                expect_version,
                body,
                reply_to,
            } = params;
            let vault = vault_from_cwd()?;
            let body = read_codeblock_content(&body)?;
            // The mutation verb desugars into the typed `comment_add`
            // element op routed through THE shared core seam (the
            // doc_sections Comments gate, author chain, and id assignment
            // live at the single constructor site); the porcelain output
            // stays byte-stable via the report's detail line.
            let op = ElementOp::CommentAdd(CommentAddOp { body, reply_to });
            let outcome =
                element_edit(&vault, &id, expect_version.as_deref().unwrap_or(""), &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
        DocCommentCommands::List { params } => {
            let P::DocCommentListParams { id, limit, offset } = params;
            let vault = vault_from_cwd()?;
            // The listing routes through the ONE comments seam so the
            // CLI and the wire cannot drift on window semantics or the
            // index-only shape (bodies are read back through
            // `comment show`).
            let result = nask_core::unified::comments(
                &vault,
                &id,
                nask_core::unified::CommentOp::List,
                None,
                None,
                None,
                None,
                limit,
                offset,
            )?;
            print_comment_index(&result);
            Ok(())
        }
        DocCommentCommands::Show { params } => {
            let P::DocCommentShowParams { id, comment_id } = params;
            cmd_comment_show(&id, &comment_id, CommentFamily::Doc)
        }
    }
}

/// The porcelain family a `comment show` invocation serves — the family
/// gate keeps each command on its own target kind (the sibling command
/// is named otherwise).
#[derive(Clone, Copy)]
enum CommentFamily {
    Doc,
    Issue,
}

/// `doc comment show` / `issue comment show`: print one comment by its
/// id through the shared `comments` seam (`op: show` — a top-level
/// comment prints threaded with its reply subtree; a reply prints on its
/// own).
fn cmd_comment_show(id: &str, comment_id: &str, family: CommentFamily) -> anyhow::Result<()> {
    let vault = vault_from_cwd()?;
    let resolved = nask_core::target::resolve(&vault, id)?;
    let kind = resolved.kind();
    // A register entry is a doc-shaped read even before the resolver types
    // it as one: the shared comments seam serves it an empty thread, so the
    // porcelain family gate must not refuse the read by kind.
    let registered = resolved.protection_context(&vault).is_registered();
    match family {
        CommentFamily::Doc => anyhow::ensure!(
            kind == nask_core::target::TargetKind::ImportedDoc || registered,
            "doc comment show serves doc targets; {id} resolves to {kind:?} — \
             use issue comment show for issues"
        ),
        CommentFamily::Issue => anyhow::ensure!(
            matches!(
                kind,
                nask_core::target::TargetKind::LiveIssue
                    | nask_core::target::TargetKind::ArchivedIssue
            ),
            "issue comment show serves issue targets; {id} resolves to {kind:?} — \
             use doc comment show for docs"
        ),
    }
    let result = nask_core::unified::comments(
        &vault,
        id,
        nask_core::unified::CommentOp::Show,
        Some(comment_id),
        None,
        None,
        None,
        None,
        0,
    )?;
    let comment = result
        .comment
        .context("the selected comment is missing from the listing")?;
    print_comment_thread(std::slice::from_ref(&comment));
    Ok(())
}

/// Print an index-only comment listing: `id author at` per entry (a
/// reply carries its `(reply to <parent>)` marker), the applied window
/// beside the thread's entry count, and the version token. Bodies are not
/// carried — `comment show` reads one back.
fn print_comment_index(result: &nask_core::unified::CommentsResult) {
    if result.comments.is_empty() {
        match result.total {
            Some(total) if total > 0 => {
                println!(
                    "{}: no comments in this window (thread: {total})",
                    result.id
                );
            }
            _ => println!("{}: no comments", result.id),
        }
    } else {
        for entry in &result.comments {
            match &entry.reply_to {
                Some(parent) => println!(
                    "{} {} {} (reply to {parent})",
                    entry.id, entry.author, entry.at
                ),
                None => println!("{} {} {}", entry.id, entry.author, entry.at),
            }
        }
    }
    if let Some(total) = result.total {
        let limit = result
            .limit
            .map_or_else(|| "all".to_string(), |limit| limit.to_string());
        println!(
            "showing {} of {total} comment(s) (limit: {limit}, offset: {})",
            result.comments.len(),
            result.offset.unwrap_or(0),
        );
    }
    // Print the SHA-256 token.
    println!("version: {}", result.version);
}

/// Print a comment thread: `id author at` per entry, body indented
/// underneath, replies indented one level deeper.
fn print_comment_thread(comments: &[comment::DocComment]) {
    fn walk(comments: &[comment::DocComment], depth: usize) {
        let pad = "  ".repeat(depth);
        for comment in comments {
            println!("{pad}{} {} {}", comment.id, comment.author, comment.at);
            for line in comment.body.lines() {
                println!("{pad}  {line}");
            }
            walk(&comment.replies, depth + 1);
        }
    }
    walk(comments, 0);
}

/// `doc import`: make foreign markdown files nask docs. A file inside the
/// docs tree takes the frontmatter route — the auto fields (`id`, `type`,
/// `title`, `created`, `updated`) are added, every existing frontmatter key
/// and the body are preserved byte-for-byte (no section backfill by default;
/// `--skeleton-only` opts into the headings-only backfill, and `--raw`
/// imports as the shape-free `raw` caliber). A file outside both content
/// roots takes the register route: nask records the file in place and writes
/// no byte of it. An ADR keeps the number it names and takes the next free
/// one when it names none; the number is written in the frontmatter and
/// welded into the destination name, and a number another document claims
/// refuses that path before anything is written. Conversion is an explicit
/// opt-in: `doctor --fix` reports non-conformant docs but never rewrites
/// them. `--dry-run` prints what would change without writing.
///
/// Each path is processed independently: a bad file is reported by name
/// and the remaining paths still run; the command exits 2 when any path
/// failed. The per-file report is verbose: path, route, resolved type, the
/// frontmatter keys added, and the sections added (or "unchanged"); a
/// register entry that shares its stem reports every candidate and the
/// spelling that names it.
fn cmd_doc_import(
    paths: &[PathBuf],
    dry_run: bool,
    skeleton_only: bool,
    raw: bool,
    doc_type: Option<&str>,
    expect_version: &[String],
) -> anyhow::Result<()> {
    let vault = vault_from_cwd()?;
    // The schema is parsed once per run; a malformed nask.yaml aborts
    // the whole batch with a loud error and exit 2 (the schema-load
    // error semantics; the per-file loop uses the cached
    // schema so a single load failure is reported once).
    let schema = match doc::load_schema(&vault) {
        Ok(schema) => schema,
        Err(error) => {
            eprintln!("import: {error}");
            std::process::exit(nask::EXIT_ERROR);
        }
    };
    let _ = schema; // the checked seam reloads per call; the load here is for fail-fast.
    let annotations = tool_annotations_for_cli();
    let opts = doc::ImportOptions {
        dry_run,
        skeleton_only,
        raw,
    };
    let mut failed = 0usize;
    let mut converted = 0usize;
    // The expect_version tokens are matched positionally to `paths`: a file
    // at index i uses `expect_version[i]` when supplied, an empty string
    // otherwise. The checked seam only enforces the token on the
    // overwrite path; fresh-conversion and no-op paths accept an empty
    // token.
    for (index, input) in paths.iter().enumerate() {
        let token = expect_version.get(index).map_or("", String::as_str);
        match import_one(
            &vault,
            &input.to_string_lossy(),
            token,
            opts,
            doc_type,
            &annotations,
        ) {
            Ok(ImportReport::Converted) => converted += 1,
            Ok(ImportReport::NoOp) => {}
            Err(message) => {
                eprintln!("import: {}: {message}", input.display());
                failed += 1;
            }
        }
    }
    println!("imported {converted} file(s)");
    if failed > 0 {
        std::process::exit(nask::EXIT_ERROR);
    }
    Ok(())
}

/// What one import input did: a conversion or registration that counts, or
/// a no-op that reports the state it found.
enum ImportReport {
    /// The file was converted or registered.
    Converted,
    /// The file was already a doc, or already managed.
    NoOp,
}

/// Resolve one import input, take its route, and print its per-file
/// report. The error is the message for that file; the caller keeps the
/// remaining paths running.
fn import_one(
    vault: &Vault,
    input: &str,
    token: &str,
    opts: doc::ImportOptions,
    doc_type: Option<&str>,
    annotations: &[ToolAnnotation],
) -> Result<ImportReport, String> {
    let target = doc::resolve_import(vault, input).map_err(|error| error.to_string())?;
    if target.route == doc::ImportRoute::Register {
        return import_register_file(vault, &target.path, input, opts, doc_type, annotations);
    }
    let path = target.path;
    match doc::import_frontmatter_entry(vault, &path, opts, doc_type, token) {
        Ok(doc::ImportOutcome::Converted {
            added,
            sections_added,
            doc_type,
            path,
            relocated_from,
        }) => {
            println!(
                "{} {} (route: frontmatter, type: {doc_type}{})",
                if opts.dry_run {
                    "dry-run: would import"
                } else {
                    "imported"
                },
                import_location(vault, &path, relocated_from.as_deref()),
                import_detail(&added, &sections_added)
            );
            Ok(ImportReport::Converted)
        }
        Ok(doc::ImportOutcome::AlreadyNote {
            expected_base: _,
            path,
            relocated_from,
            added,
        }) => {
            let detail = import_detail(&added, &[]);
            let Some(from) = relocated_from else {
                println!(
                    "already a doc: {} (route: frontmatter{detail})",
                    nask_core::graph::vault_relative_path(vault, &path)
                );
                return Ok(ImportReport::NoOp);
            };
            println!(
                "{} {} → {} (route: frontmatter{detail})",
                if opts.dry_run {
                    "dry-run: would move"
                } else {
                    "already a doc:"
                },
                nask_core::graph::vault_relative_path(vault, &from),
                nask_core::graph::vault_relative_path(vault, &path)
            );
            Ok(ImportReport::NoOp)
        }
        Ok(doc::ImportOutcome::AlreadyManaged) => {
            println!(
                "already managed: {} (route: register)",
                nask_core::graph::vault_relative_path(vault, &path)
            );
            Ok(ImportReport::NoOp)
        }
        Err(error) => Err(error.to_string()),
    }
}

/// The location prose of an import: the final path, or the move it took.
fn import_location(
    vault: &Vault,
    final_path: &std::path::Path,
    relocated_from: Option<&std::path::Path>,
) -> String {
    let final_display = nask_core::graph::vault_relative_path(vault, final_path);
    match relocated_from {
        Some(from) => format!(
            "{} → {final_display}",
            nask_core::graph::vault_relative_path(vault, from)
        ),
        None => final_display,
    }
}

/// Import one out-of-root file through the register route.
fn import_register_file(
    vault: &Vault,
    path: &std::path::Path,
    input: &str,
    opts: doc::ImportOptions,
    doc_type: Option<&str>,
    annotations: &[ToolAnnotation],
) -> Result<ImportReport, String> {
    let _ = input;
    match doc::import_register_entry(vault, path, opts, doc_type, annotations) {
        Ok(doc::RegisterImportOutcome::Registered {
            key,
            declared_type,
            collision,
            collision_error,
        }) => {
            println!(
                "{} ./{key} (route: register, type: {declared_type})",
                if opts.dry_run {
                    "dry-run: would register"
                } else {
                    "registered"
                }
            );
            if let Some(collision) = collision {
                print_stem_collision(&collision);
            }
            if let Some(reason) = collision_error {
                println!("  collision report unavailable: {reason}");
            }
            Ok(ImportReport::Converted)
        }
        Ok(doc::RegisterImportOutcome::Updated {
            key,
            declared_type,
            previous_type,
        }) => {
            println!(
                "{} ./{key} (route: register, type: {declared_type}, was: {previous_type})",
                if opts.dry_run {
                    "dry-run: would update"
                } else {
                    "updated"
                }
            );
            Ok(ImportReport::Converted)
        }
        Ok(doc::RegisterImportOutcome::AlreadyManaged) => {
            println!("already managed: {input} (route: register)");
            Ok(ImportReport::NoOp)
        }
        Err(error) => Err(error.to_string()),
    }
}

/// The trailing detail of a frontmatter import line.
fn import_detail(added: &[String], sections_added: &[String]) -> String {
    if added.is_empty() && sections_added.is_empty() {
        return ", unchanged".to_string();
    }
    let mut parts = Vec::new();
    if !added.is_empty() {
        parts.push(format!("frontmatter added: {}", added.join(", ")));
    }
    if !sections_added.is_empty() {
        parts.push(format!("sections added: {}", sections_added.join(", ")));
    }
    format!(", {}", parts.join("; "))
}

/// Print the ambiguity an entry's shared stem created: the consequence
/// first, then every candidate with the spelling that names it alone.
fn print_stem_collision(collision: &doc::StemCollision) {
    match &collision.bare_spelling {
        doc::BareSpelling::Ambiguous => println!(
            "  stem {} is now ambiguous: the bare name resolves nothing",
            collision.stem
        ),
        doc::BareSpelling::ResolvesCitation(id) => println!(
            "  stem {} is shared: the bare name resolves the citation {id}",
            collision.stem
        ),
    }
    for candidate in &collision.candidates {
        println!(
            "  - {} {} — spell it {}",
            match candidate.class {
                doc::StemCandidateClass::DocsTreeDoc => "docs-tree document",
                doc::StemCandidateClass::RegisterKey => "register entry",
                doc::StemCandidateClass::LiveIssue => "live issue",
                doc::StemCandidateClass::ArchivedIssue => "archived issue",
                doc::StemCandidateClass::DocFrontmatterId => "document carrying the id",
            },
            candidate.reference,
            candidate.escape
        );
    }
}

/// `doc unmanage`: remove one register entry and leave the file exactly as
/// it is. The inverse of importing an out-of-root file.
fn cmd_doc_unmanage(path: &str) -> anyhow::Result<()> {
    let vault = vault_from_cwd()?;
    let annotations = tool_annotations_for_cli();
    let report = doc::unmanage_doc(&vault, path, &annotations)
        .map_err(|error| anyhow::anyhow!("{path}: {error}"))?;
    println!(
        "unmanaged ./{} (type: {}); no file was written",
        report.key, report.declared_type
    );
    Ok(())
}

/// `doc repair-links`: repair inbound links naming a vanished path after a
/// user-made move. Prints the plan before any write and honours `--dry-run`.
fn cmd_doc_repair_links(moved_from: &str, moved_to: &str, dry_run: bool) -> anyhow::Result<()> {
    let vault = vault_from_cwd()?;
    let print_plan = |report: &doc::RepairLinksReport| {
        println!("repair-links: {} -> {}", report.moved_from, report.moved_to);
        for entry in &report.rewritten {
            println!(
                "  rewrite {} -> {}",
                entry.source,
                entry.destinations.join(", ")
            );
        }
        for source in &report.skipped {
            println!("  skip (protected) {source}");
        }
        for source in &report.archived {
            println!("  skip (archived) {source}");
        }
        if report.rewritten.is_empty() {
            println!("  no links to rewrite");
        }
        if dry_run {
            println!("dry run: no files written");
        }
    };
    match doc::repair_links_checked_with_report(&vault, moved_from, moved_to, dry_run, &print_plan)
    {
        Ok(report) => {
            if !dry_run {
                println!(
                    "applied: {} source file(s) rewritten",
                    report.rewritten.len()
                );
            }
            Ok(())
        }
        Err(doc::DocError::PartialMove(partial)) => {
            print_partial_move(&vault, &partial);
            anyhow::bail!("{}", partial.notice());
        }
        Err(error) => Err(error.into()),
    }
}

/// `doc rename`: move a doc to a new destination and update the inbound
/// `wikilink/markdown_link` references the move can relocate (an id-spelled
/// one is preserved; a reference inside a managed `## History` or
/// `## Comments` span is never rewritten and the report names the file).
///
/// Exactly one of `--new-stem` / `--path` is required. `--new-stem` lands a
/// docs-tree document in its type's directory with its sub-path preserved,
/// and a registered file in its current parent with its register key
/// rewritten. `--path` names the destination file verbatim; it may not
/// cross the content-root boundary between the register and the docs tree.
///
/// Requires an `--expect-version` token for the target doc's current bytes.
/// The seam validates the token against the current doc before any rename or
/// rewrite; per-file inbound-link rewrites are version-checked independently
/// so a stale inbound file blocks the rename (the doc stays at its original
/// path with the inbound links unchanged). A markdown destination that
/// resolves to nothing before the move but would resolve to a file after it
/// stops the rename before its first write. The new stem must be a safe slug
/// (lowercase alnum + hyphens); an unsafe stem fails loudly.
fn cmd_doc_rename(
    id: &str,
    new_stem: Option<&str>,
    path: Option<&str>,
    expect_version: &str,
) -> anyhow::Result<()> {
    let vault = vault_from_cwd()?;
    // The pre-rename bytes: the lint delta's baseline and the old path the
    // report compares against. The set of rewritten files comes from the
    // transaction itself — a second graph snapshot would be a different
    // view of the vault from the one that did the writes.
    let doc = doc::read_doc(&vault, id)?;
    let old_path = doc.path;
    let pre_text = doc.doc.to_markdown();
    let annotations = tool_annotations_for_cli();
    let outcome = match doc::doc_rename_checked_reporting_with_destination_annotated(
        &vault,
        id,
        new_stem,
        path,
        expect_version,
        &annotations,
    ) {
        Ok(outcome) => outcome,
        // A move that wrote before it failed is a partial effect: report
        // it as one, never as a rejection.
        Err(doc::DocError::PartialMove(partial)) => {
            print_partial_move(&vault, &partial);
            anyhow::bail!("{}", partial.notice());
        }
        Err(error) => return Err(error.into()),
    };
    let new_path = outcome.path;
    let new_version = outcome.version;
    for warning in &outcome.warnings {
        print_warning(warning);
    }
    // The post-rename lint figure is the delta vs the pre-rename text
    // the caller just read — a rename does not touch the body of an
    // inbound file it only repoints. A report that cannot finish its own
    // verification comes back degraded, never as a failed move.
    let report = nask_core::graph::rename_report(
        &vault,
        &old_path,
        &new_path,
        nask_core::graph::RenameCoverage {
            rewritten: &outcome.rewritten,
            skipped: &outcome.skipped,
            managed_write: outcome.managed_write,
            register: Some(&outcome.register),
            stale_forward_targets: &outcome.stale_forward_targets,
        },
        &pre_text,
    );
    println!(
        "renamed -> {}",
        nask_core::graph::vault_relative_path(&vault, &new_path)
    );
    print_move_report(&report, &new_version);
    // A failed link check here is a contract violation, not a partial
    // rename: the plan proved its coverage and destinations before the
    // move committed. The notice says so and names what to look at.
    if let Some(notice) = nask_core::graph::rename_verification_notice(&vault, &new_path, &report) {
        anyhow::bail!("{notice}");
    }
    Ok(())
}

/// Print the verification report of a move — the same lines for the rename
/// and the category relocation, so the two surfaces cannot drift.
fn print_move_report(report: &nask_core::graph::RenameReport, version: &str) {
    // Verification report: the agent always sees that the bookkeeping
    // edit "compiled".
    println!(
        "touched: {} {}",
        report.touched.len(),
        if report.touched.len() == 1 {
            "file"
        } else {
            "files"
        }
    );
    println!(
        "reparse: {}",
        if report.reparse_ok { "ok" } else { "failed" }
    );
    println!("markdown lint: {} new findings", report.new_lint_findings);
    println!(
        "files: {} resolved, {} unresolved",
        report.files_resolved, report.files_unresolved
    );
    println!("version: {version}");
    if let Some(reason) = &report.verification_incomplete {
        println!("verification: incomplete");
        println!("verification detail: {reason}");
    }
}

/// Print the machine-readable half of a partial move on stdout: both
/// paths, the phases that completed, and the retry token.
fn print_partial_move(vault: &Vault, partial: &doc::PartialMove) {
    println!("move: partial");
    println!(
        "from: {}",
        nask_core::graph::vault_relative_path(vault, &partial.from)
    );
    println!(
        "to: {}",
        nask_core::graph::vault_relative_path(vault, &partial.to)
    );
    let completed = if partial.completed.is_empty() {
        "none".to_string()
    } else {
        partial
            .completed
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };
    println!("completed: {completed}");
    println!(
        "inbound rewrites: {} of {}",
        partial.inbound.written, partial.inbound.planned
    );
    match &partial.version {
        Some(version) => println!("version: {version}"),
        None => println!("version: unreadable"),
    }
    println!("error: {}", partial.cause_text());
}

/// `doc category`: get or set the research-note category. `set` moves
/// the file into `docs/research/<category>/` (the subdir IS the
/// category), updates the frontmatter through the canonical write path,
/// rewrites every inbound reference it can relocate to the moved file's
/// own relative destination (an id-spelled one stays byte-identical; a
/// reference inside a managed `## History` or `## Comments` span is
/// never rewritten; a markdown destination that resolves to nothing
/// before the move but would resolve to a file after it stops the move
/// before any write), and prints the moved-from/moved-to pair.
fn cmd_doc_category(command: DocCategoryCommands) -> anyhow::Result<()> {
    match command {
        DocCategoryCommands::Get { params } => {
            let P::DocRefParams { id } = params;
            let vault = vault_from_cwd()?;
            let doc = doc::read_doc(&vault, &id)?;
            let category = doc::doc_category(&vault, &id)?;
            println!("{category}");
            // Print the SHA-256 token.
            println!("version: {}", doc.version());
            Ok(())
        }
        DocCategoryCommands::Set { params } => {
            let P::DocCategorySetParams {
                id,
                expect_version,
                category,
            } = params;
            let vault = vault_from_cwd()?;
            // The file-moving op runs through the shared element-op
            // seam (atomic move + frontmatter refresh; it must be its
            // batch's sole op).
            let op = ElementOp::CategorySet(CategorySetOp { category });
            let outcome = element_edit(&vault, &id, &expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            // The move reports the same account the rename does: the
            // transaction's touched files, parse/lint state, and the files
            // carrying a reference the move could not rewrite — the moved
            // document itself may be among them, named at its destination.
            if let Some(report) = &outcome.verification {
                print_move_report(report, &outcome.result.version);
                if let Some(notice) =
                    nask_core::graph::move_verification_notice(&vault, &outcome.path, report)
                {
                    anyhow::bail!("{notice}");
                }
            }
            Ok(())
        }
    }
}

/// `doc codeblock`: structured fenced code-block edits. The doc is
/// re-read, the op runs in memory, and the result is written back with the
/// auto fields (`updated`) refreshed — the
/// same write path as `doc edit`.
fn cmd_doc_codeblock(command: CodeblockCommands) -> anyhow::Result<()> {
    match command {
        CodeblockCommands::List { params } => {
            let nask_core::params::DocRefParams { id } = params;
            let vault = vault_from_cwd()?;
            let doc = doc::read_doc(&vault, &id)?;
            let blocks = codeblock::codeblocks(&doc.doc.to_markdown());
            print_codeblock_table(&blocks);
            // Print the SHA-256 token.
            println!("version: {}", doc.version());
            Ok(())
        }
        CodeblockCommands::Add {
            id,
            expect_version,
            index,
            lang,
            section,
            content,
        } => {
            let vault = vault_from_cwd()?;
            let content = read_codeblock_content(&content)?;
            // The MD040 language requirement lives at its single site
            // (the op constructor); the CLI desugars into the same typed
            // element op the `edit` tool takes, and the porcelain output
            // stays byte-stable via the report's detail lines.
            // `--section` routes to the section-targeted add (a `/`
            // inside a heading title is spelled with a doubled slash).
            let path = section.as_deref().map_or_default(parse_section_path);
            let op = ElementOp::CodeblockAdd(CodeblockAddOp {
                index,
                lang,
                content,
                path,
            });
            let outcome =
                element_edit(&vault, &id, expect_version.as_deref().unwrap_or(""), &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
        CodeblockCommands::Edit { params } => {
            let P::DocCodeBlockEditParams {
                id,
                expect_version,
                index,
                lang,
                content,
            } = params;
            let vault = vault_from_cwd()?;
            let content = content.as_deref().map(read_codeblock_content).transpose()?;
            // Routed through the shared element-op seam.
            let op = ElementOp::CodeblockEdit(CodeblockEditOp {
                index,
                lang,
                content,
            });
            let outcome = element_edit(&vault, &id, &expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
        CodeblockCommands::Remove { params } => {
            let P::DocCodeBlockRemoveParams {
                id,
                expect_version,
                index,
            } = params;
            let vault = vault_from_cwd()?;
            // Routed through the shared element-op seam.
            let op = ElementOp::CodeblockRemove(CodeblockRemoveOp { index });
            let outcome = element_edit(&vault, &id, &expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
    }
}

/// `doc details`: collapsible `<details>`-block edits. The doc is
/// re-read, the op runs in memory on the full document text, and the
/// result is written back with the auto field (`updated`) refreshed —
/// the same write path as
/// `doc edit`. Indices address top-level blocks; nested details are
/// content of their outer block.
fn cmd_doc_details(command: DocDetailsCommands) -> anyhow::Result<()> {
    match command {
        DocDetailsCommands::List { params } => {
            let P::DocRefParams { id } = params;
            let vault = vault_from_cwd()?;
            let doc = doc::read_doc(&vault, &id)?;
            let scan = nask_core::details::details_blocks(&doc.doc.to_markdown());
            print_details_table(&scan);
            // Print the SHA-256 token.
            println!("version: {}", doc.version());
            Ok(())
        }
        DocDetailsCommands::Add { params } => {
            let P::DocDetailsAddParams {
                id,
                expect_version,
                index,
                summary,
                content,
            } = params;
            let vault = vault_from_cwd()?;
            let content = read_codeblock_content(&content)?;
            // Routed through the shared element-op seam (porcelain
            // output byte-stable via the report's detail lines).
            let op = ElementOp::DetailsAdd(DetailsAddOp {
                index,
                summary,
                content,
            });
            let outcome =
                element_edit(&vault, &id, expect_version.as_deref().unwrap_or(""), &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
        DocDetailsCommands::Edit { params } => {
            let P::DocDetailsEditParams {
                id,
                expect_version,
                index,
                summary,
                content,
            } = params;
            let vault = vault_from_cwd()?;
            let content = content.as_deref().map(read_codeblock_content).transpose()?;
            // Routed through the shared element-op seam.
            let op = ElementOp::DetailsEdit(DetailsEditOp {
                index,
                summary,
                content,
            });
            let outcome = element_edit(&vault, &id, &expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
        DocDetailsCommands::Remove { params } => {
            let P::DocDetailsRemoveParams {
                id,
                expect_version,
                index,
            } = params;
            let vault = vault_from_cwd()?;
            // Routed through the shared element-op seam.
            let op = ElementOp::DetailsRemove(DetailsRemoveOp { index });
            let outcome = element_edit(&vault, &id, &expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
    }
}

/// Render the `doc details list` table: index, summary, line range
/// (with an `(open)` marker for unterminated blocks).
fn print_details_table(scan: &nask_core::details::DetailsScan) {
    let headers = ["index", "summary", "lines"];
    let rows: Vec<[String; 3]> = scan
        .blocks
        .iter()
        .map(|block| {
            let lines = if block.closed {
                format!("{}-{}", block.start_line, block.end_line)
            } else {
                format!("{}-{} (open)", block.start_line, block.end_line)
            };
            [block.index.to_string(), block.summary.clone(), lines]
        })
        .collect();
    let widths: [usize; 3] = std::array::from_fn(|col| {
        rows.iter()
            .map(|row| row[col].width())
            .chain(std::iter::once(headers[col].width()))
            .max()
            .unwrap_or(0)
    });
    print_row(&headers.map(str::to_string), &widths);
    for row in &rows {
        print_row(row, &widths);
    }
    for line in &scan.stray_closes {
        println!("(stray </details> on line {line})");
    }
    if rows.is_empty() && scan.stray_closes.is_empty() {
        println!("(no details blocks)");
    }
}

/// `doc section`: heading-path anchored section edits. The doc is
/// re-read, the op runs in memory on the body, and the result is written
/// back with the auto field (`updated`) refreshed — the
/// same write path as `doc edit`. Heading paths match
/// the `section_by_path` semantics: exact titles, first match wins,
/// children included.
fn cmd_doc_section(command: DocSectionCommands) -> anyhow::Result<()> {
    match command {
        DocSectionCommands::Read { params } => {
            let P::DocSectionReadParams { id, path } = params;
            let vault = vault_from_cwd()?;
            let doc = doc::read_doc(&vault, &id)?;
            let path_refs: Vec<&str> = path.iter().map(String::as_str).collect();
            let section = edit_ops::section_read(
                &doc.doc.body,
                &path_refs,
                edit_ops::SpanOwnership::for_context(target::context_for_path(
                    &vault,
                    target::TargetKind::ImportedDoc,
                    &doc.path,
                )),
            )?;
            print!("{section}");
            // Print the SHA-256 token so a human or scraper can pipe it
            // into a subsequent mutating call without re-reading.
            println!("version: {}", doc.version());
            Ok(())
        }
        DocSectionCommands::Add { params } => {
            // Position validated at its single site (the op
            // constructor).
            let P::DocSectionAddParams {
                id,
                expect_version,
                content,
                position,
                path,
            } = params;
            let vault = vault_from_cwd()?;
            let content = read_codeblock_content(&content)?;
            let op = ElementOp::SectionAdd(SectionAddOp {
                content,
                position,
                path,
            });
            let outcome =
                element_edit(&vault, &id, expect_version.as_deref().unwrap_or(""), &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
        DocSectionCommands::Move { params } => {
            let P::DocSectionMoveParams {
                id,
                expect_version,
                from,
                to,
            } = params;
            let vault = vault_from_cwd()?;
            // Routed through the shared element-op seam.
            let op = ElementOp::SectionMove(SectionMoveOp { from, to });
            let outcome = element_edit(&vault, &id, &expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
        DocSectionCommands::Delete { params } => {
            let P::DocSectionDeleteParams {
                id,
                expect_version,
                path,
            } = params;
            let vault = vault_from_cwd()?;
            // Routed through the shared element-op seam.
            let op = ElementOp::SectionDelete(SectionDeleteOp { path });
            let outcome = element_edit(&vault, &id, &expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
    }
}

/// `doc table`: GFM table edits on the first table of a section. The
/// doc is re-read, the op runs in memory on the body, and the result is
/// written back with the auto fields recomputed — the same write path
/// as `doc edit`. Rendering pads every cell to the widest cell of its
/// column by display width, so CJK and emoji cells align (they count
/// double).
fn cmd_doc_table(command: DocTableCommands) -> anyhow::Result<()> {
    match command {
        DocTableCommands::Rows { params } => {
            let P::DocTableRowsParams { id, path } = params;
            let vault = vault_from_cwd()?;
            let doc = doc::read_doc(&vault, &id)?;
            let path_refs: Vec<&str> = path.iter().map(String::as_str).collect();
            let rows = edit_ops::table_rows(
                &doc.doc.body,
                &path_refs,
                edit_ops::SpanOwnership::for_context(target::context_for_path(
                    &vault,
                    target::TargetKind::ImportedDoc,
                    &doc.path,
                )),
            )?;
            print_table(&rows);
            // Print the SHA-256 token.
            println!("version: {}", doc.version());
            Ok(())
        }
        DocTableCommands::InsertRow { params } => {
            let P::DocTableInsertRowParams {
                id,
                expect_version,
                row,
                path,
            } = params;
            let vault = vault_from_cwd()?;
            // Routed through the shared element-op seam.
            let op = ElementOp::TableInsertRow(TableInsertRowOp { row, path });
            let outcome =
                element_edit(&vault, &id, expect_version.as_deref().unwrap_or(""), &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
        DocTableCommands::InsertColumn { params } => {
            let P::DocTableInsertColumnParams {
                id,
                expect_version,
                header,
                values,
                path,
            } = params;
            let vault = vault_from_cwd()?;
            // Routed through the shared element-op seam.
            let op = ElementOp::TableInsertColumn(TableInsertColumnOp {
                header,
                values,
                path,
            });
            let outcome = element_edit(&vault, &id, &expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
    }
}

/// Render a table's rows (header first) as display-width-aligned lines.
fn print_table(rows: &[Vec<String>]) {
    let ncols = rows.first().map_or(0, Vec::len);
    let mut widths = vec![0usize; ncols];
    for row in rows {
        for (col, cell) in row.iter().enumerate() {
            widths[col] = widths[col].max(cell.width());
        }
    }
    for row in rows {
        print_row(row, &widths);
    }
}

/// `doc item`: append a list item to the last list of a section (or
/// start a new list). Same write path as the other doc edits.
fn cmd_doc_item(command: DocItemCommands) -> anyhow::Result<()> {
    match command {
        DocItemCommands::Add { params } => {
            let P::DocItemAddParams {
                id,
                expect_version,
                item,
                bullet,
                path,
            } = params;
            let vault = vault_from_cwd()?;
            // Routed through the shared element-op seam (the default
            // bullet applies at the single site).
            let op = ElementOp::ItemAdd(ItemAddOp {
                item,
                bullet: Some(bullet),
                path,
            });
            let outcome =
                element_edit(&vault, &id, expect_version.as_deref().unwrap_or(""), &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
    }
}

/// `doc callout`: append a `> [!KIND]` callout at the end of a section.
/// Routed through the shared element-op seam (porcelain output
/// byte-stable).
fn cmd_doc_callout(command: DocCalloutCommands) -> anyhow::Result<()> {
    match command {
        DocCalloutCommands::Add { params } => {
            let P::DocCalloutAddParams {
                id,
                expect_version,
                kind,
                text,
                path,
            } = params;
            let vault = vault_from_cwd()?;
            let text = read_codeblock_content(&text)?;
            let op = ElementOp::CalloutAdd(CalloutAddOp { kind, text, path });
            let outcome =
                element_edit(&vault, &id, expect_version.as_deref().unwrap_or(""), &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
    }
}

/// `doc link`: markdown link edits. Targets are validated against the
/// vault's markdown files (an `http(s)://` URL or a path that resolves —
/// vault-root-relative `docs/...` or source-relative `./` / `../`; no
/// self-links) and written in the canonical source-relative form, so
/// agents never hand-edit link text. Same write path as the other doc
/// edits.
///
/// The mutation verbs desugar into typed element ops routed through
/// THE shared core seam — validation lives at its single site and the
/// porcelain output stays byte-stable via the reports' detail lines.
fn cmd_doc_link(command: DocLinkCommands) -> anyhow::Result<()> {
    match command {
        DocLinkCommands::Add { params } => {
            let P::DocLinkAddParams {
                id,
                expect_version,
                label,
                uri,
                related,
                path,
            } = params;
            let vault = vault_from_cwd()?;
            let op = ElementOp::LinkAdd(LinkAddOp {
                label,
                uri,
                related,
                path,
            });
            let outcome =
                element_edit(&vault, &id, expect_version.as_deref().unwrap_or(""), &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
        DocLinkCommands::Edit { params } => {
            let P::DocLinkEditParams {
                id,
                expect_version,
                index,
                label,
                uri,
                path,
            } = params;
            let vault = vault_from_cwd()?;
            let op = ElementOp::LinkEdit(LinkEditOp {
                index,
                label,
                uri,
                path,
            });
            let outcome = element_edit(&vault, &id, &expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
        DocLinkCommands::Remove { params } => {
            let P::DocLinkRemoveParams {
                id,
                expect_version,
                index,
                path,
            } = params;
            let vault = vault_from_cwd()?;
            let op = ElementOp::LinkRemove(LinkRemoveOp { index, path });
            let outcome = element_edit(&vault, &id, &expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
        DocLinkCommands::List { params } => {
            let vault = vault_from_cwd()?;
            let doc = doc::read_doc(&vault, &params.id)?;
            let path_refs: Vec<&str> = params.path.iter().map(String::as_str).collect();
            let links = edit_ops::link_list(&doc.doc.body, &path_refs)?;
            for link in &links {
                println!("{} {} {}", link.index, link.label, link.uri);
            }
            if links.is_empty() {
                println!("(no links)");
            }
            // Print the SHA-256 token.
            println!("version: {}", doc.version());
            Ok(())
        }
    }
}

/// `doc wikilink`: wikilink edits. Targets must resolve in the vault
/// (exact path or stem match) and must not be self-links. The
/// mutation verbs desugar into typed element ops through the shared
/// core seam (porcelain output byte-stable).
fn cmd_doc_wikilink(command: DocWikilinkCommands) -> anyhow::Result<()> {
    match command {
        DocWikilinkCommands::Add { params } => {
            let P::DocWikilinkAddParams {
                id,
                expect_version,
                target,
                alias,
                path,
            } = params;
            let vault = vault_from_cwd()?;
            let op = ElementOp::WikilinkAdd(WikilinkAddOp {
                target,
                alias,
                path,
            });
            let outcome =
                element_edit(&vault, &id, expect_version.as_deref().unwrap_or(""), &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
        DocWikilinkCommands::Edit { params } => {
            let P::DocWikilinkEditParams {
                id,
                expect_version,
                index,
                target,
                alias,
                path,
            } = params;
            let vault = vault_from_cwd()?;
            let op = ElementOp::WikilinkEdit(WikilinkEditOp {
                index,
                target,
                alias,
                path,
            });
            let outcome = element_edit(&vault, &id, &expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
        DocWikilinkCommands::Remove { params } => {
            let P::DocWikilinkRemoveParams {
                id,
                expect_version,
                index,
                path,
            } = params;
            let vault = vault_from_cwd()?;
            let op = ElementOp::WikilinkRemove(WikilinkRemoveOp { index, path });
            let outcome = element_edit(&vault, &id, &expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
        DocWikilinkCommands::List { params } => {
            let P::DocWikilinkListParams { id, path } = params;
            let vault = vault_from_cwd()?;
            let doc = doc::read_doc(&vault, &id)?;
            let path_refs: Vec<&str> = path.iter().map(String::as_str).collect();
            let links = edit_ops::wikilink_list(&doc.doc.body, &path_refs)?;
            for link in &links {
                match &link.alias {
                    Some(alias) => println!("{} {} | {}", link.index, link.target, alias),
                    None => println!("{} {}", link.index, link.target),
                }
            }
            if links.is_empty() {
                println!("(no wikilinks)");
            }
            // Print the SHA-256 token.
            println!("version: {}", doc.version());
            Ok(())
        }
    }
}

/// `doc related`: tool-managed `## Related` entries on a doc — issue
/// refs as `[[PREFIX-xxxx]]` wikilinks, doc refs as `[label](docs/...)`
/// path links, external urls allowed. Every add is validated
/// (archive-aware for issues; self-links and deleted issues rejected).
///
/// The mutation verbs desugar into typed element ops routed through THE
/// shared core seam — the trio exactly-one-of rule and target
/// validation live at the single constructor site and the porcelain
/// output stays byte-stable via the reports' detail lines.
fn cmd_doc_related(command: DocRelatedCommands) -> anyhow::Result<()> {
    match command {
        DocRelatedCommands::Add { params } => {
            let vault = vault_from_cwd()?;
            let op = ElementOp::RelatedAdd(RelatedAddOp {
                issue: params.issue,
                doc: params.doc,
                uri: params.uri,
                label: params.label,
            });
            let outcome = element_edit(
                &vault,
                &params.id,
                params.expect_version.as_deref().unwrap_or(""),
                &[op],
            )?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            // The token of the persisted state after the write.
            println!("version: {}", outcome.result.version);
            Ok(())
        }
        DocRelatedCommands::Remove { params } => {
            let vault = vault_from_cwd()?;
            let op = ElementOp::RelatedRemove(RelatedRemoveOp {
                issue: params.issue,
                doc: params.doc,
                uri: params.uri,
            });
            let outcome = element_edit(&vault, &params.id, &params.expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            // The token of the persisted state after the write (a no-op
            // remove still validates the token).
            println!("version: {}", outcome.result.version);
            Ok(())
        }
        DocRelatedCommands::List { params } => {
            let P::DocRefParams { id } = params;
            let vault = vault_from_cwd()?;
            let out = links::doc_related_list(&vault, &id)?;
            for entry in &out.entries {
                let label = entry.label.as_deref().unwrap_or("");
                match entry.kind {
                    edit_ops::RelatedEntryKind::Link => {
                        println!("{} link {} [{}]", entry.index, entry.target, label);
                    }
                    edit_ops::RelatedEntryKind::Wikilink => {
                        println!(
                            "{} wikilink {}{}",
                            entry.index,
                            entry.target,
                            if label.is_empty() {
                                String::new()
                            } else {
                                format!(" | {label}")
                            }
                        );
                    }
                }
            }
            if out.entries.is_empty() {
                println!("(no related entries)");
            }
            Ok(())
        }
    }
}

/// `doc supersedes`: ID-based frontmatter `supersedes` / `superseded_by`
/// edges on a doc — validated (target resolves, no self-links, acyclic,
/// ADR-monotonic), both sides kept in sync. The mutation verbs desugar
/// into the delegated `supersedes_add`/`remove` element ops (they run
/// alone through the links seam); the porcelain output stays byte-stable
/// via the reports' detail lines.
fn cmd_doc_supersedes(command: DocSupersedesCommands) -> anyhow::Result<()> {
    match command {
        DocSupersedesCommands::Add { params } => {
            let P::DocSupersedesAddParams {
                id,
                expect_version,
                target,
            } = params;
            let vault = vault_from_cwd()?;
            let op = ElementOp::SupersedesAdd(SupersedesAddOp { target });
            let outcome = element_edit(&vault, &id, &expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            // The token of the persisted state after the write.
            println!("version: {}", outcome.result.version);
            Ok(())
        }
        DocSupersedesCommands::Remove { params } => {
            let P::DocSupersedesRemoveParams {
                id,
                expect_version,
                target,
            } = params;
            let vault = vault_from_cwd()?;
            let op = ElementOp::SupersedesRemove(SupersedesRemoveOp { target });
            let outcome = element_edit(&vault, &id, &expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            // The token of the persisted state after the write (a no-op
            // remove still validates the token).
            println!("version: {}", outcome.result.version);
            Ok(())
        }
        DocSupersedesCommands::List { params } => {
            let P::DocRefParams { id } = params;
            let vault = vault_from_cwd()?;
            let out = links::doc_supersedes_list(&vault, &id)?;
            print_supersedes_lists(&out);
            Ok(())
        }
    }
}

/// `issue related`: the mirror of `doc related` on issue bodies.
/// The mutation verbs desugar into typed element ops routed through THE
/// shared core seam (the issue pipeline answers issue targets); the
/// porcelain output stays byte-stable.
fn cmd_issue_related(command: IssueRelatedCommands) -> anyhow::Result<()> {
    match command {
        IssueRelatedCommands::Add { params } => {
            let vault = vault_from_cwd()?;
            let op = ElementOp::RelatedAdd(RelatedAddOp {
                issue: params.issue,
                doc: params.doc,
                uri: params.uri,
                label: params.label,
            });
            let outcome = element_edit(
                &vault,
                &params.id,
                params.expect_version.as_deref().unwrap_or(""),
                &[op],
            )?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            // The token of the persisted state after the write.
            println!("version: {}", outcome.result.version);
            Ok(())
        }
        IssueRelatedCommands::Remove { params } => {
            let vault = vault_from_cwd()?;
            let op = ElementOp::RelatedRemove(RelatedRemoveOp {
                issue: params.issue,
                doc: params.doc,
                uri: params.uri,
            });
            let outcome = element_edit(&vault, &params.id, &params.expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            // The token of the persisted state after the write (a no-op
            // remove still validates the token).
            println!("version: {}", outcome.result.version);
            Ok(())
        }
        IssueRelatedCommands::List { params } => {
            let P::IssueRefParams { id } = params;
            let vault = vault_from_cwd()?;
            let out = links::issue_related_list(&vault, &id)?;
            for entry in &out.entries {
                let label = entry.label.as_deref().unwrap_or("");
                match entry.kind {
                    edit_ops::RelatedEntryKind::Link => {
                        println!("{} link {} [{}]", entry.index, entry.target, label);
                    }
                    edit_ops::RelatedEntryKind::Wikilink => {
                        println!(
                            "{} wikilink {}{}",
                            entry.index,
                            entry.target,
                            if label.is_empty() {
                                String::new()
                            } else {
                                format!(" | {label}")
                            }
                        );
                    }
                }
            }
            if out.entries.is_empty() {
                println!("(no related entries)");
            }
            Ok(())
        }
    }
}

/// `issue supersedes`: the mirror of `doc supersedes` on issue
/// frontmatter. The mutation verbs desugar into the delegated
/// `supersedes_add`/`remove` element ops (the issue pipeline delegates
/// them to the links seam); the porcelain output stays byte-stable.
fn cmd_issue_supersedes(command: IssueSupersedesCommands) -> anyhow::Result<()> {
    match command {
        IssueSupersedesCommands::Add { params } => {
            let P::IssueSupersedesAddParams {
                id,
                expect_version,
                target,
            } = params;
            let vault = vault_from_cwd()?;
            let op = ElementOp::SupersedesAdd(SupersedesAddOp { target });
            let outcome = element_edit(&vault, &id, &expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            // The token of the persisted state after the write.
            println!("version: {}", outcome.result.version);
            Ok(())
        }
        IssueSupersedesCommands::Remove { params } => {
            let P::IssueSupersedesRemoveParams {
                id,
                expect_version,
                target,
            } = params;
            let vault = vault_from_cwd()?;
            let op = ElementOp::SupersedesRemove(SupersedesRemoveOp { target });
            let outcome = element_edit(&vault, &id, &expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            // The token of the persisted state after the write (a no-op
            // remove still validates the token).
            println!("version: {}", outcome.result.version);
            Ok(())
        }
        IssueSupersedesCommands::List { params } => {
            let P::IssueRefParams { id } = params;
            let vault = vault_from_cwd()?;
            let out = links::issue_supersedes_list(&vault, &id)?;
            print_supersedes_lists(&out);
            Ok(())
        }
    }
}

/// Print a supersedes result's two lists.
fn print_supersedes_lists(out: &links::SupersedesOut) {
    println!("supersedes: [{}]", out.supersedes.join(", "));
    println!("superseded_by: [{}]", out.superseded_by.join(", "));
}

/// `issue deps`: directed `blocked_by` / `blocks` dependency edges on
/// issue frontmatter — the target must resolve to a live or
/// closed-archived issue, the inverse edge is kept in sync, self-edges
/// are rejected and other cycles are legal writes (`doctor` flags them).
/// The mutation verbs desugar into the delegated `deps_add`/`remove`
/// element ops (the issue pipeline delegates them to the links seam);
/// the porcelain output stays byte-stable.
fn cmd_issue_deps(command: IssueDepsCommands) -> anyhow::Result<()> {
    match command {
        IssueDepsCommands::Add { params } => {
            let P::IssueDepsAddParams {
                id,
                expect_version,
                target,
            } = params;
            let vault = vault_from_cwd()?;
            let op = ElementOp::DepsAdd(DepsAddOp { target });
            let outcome = element_edit(&vault, &id, &expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            // The token of the persisted state after the write.
            println!("version: {}", outcome.result.version);
            Ok(())
        }
        IssueDepsCommands::Remove { params } => {
            let P::IssueDepsRemoveParams {
                id,
                expect_version,
                target,
            } = params;
            let vault = vault_from_cwd()?;
            let op = ElementOp::DepsRemove(DepsRemoveOp { target });
            let outcome = element_edit(&vault, &id, &expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            // The token of the persisted state after the write (a no-op
            // remove still validates the token).
            println!("version: {}", outcome.result.version);
            Ok(())
        }
        IssueDepsCommands::List { params } => {
            let P::IssueRefParams { id } = params;
            let vault = vault_from_cwd()?;
            let out = links::issue_deps_list(&vault, &id)?;
            print_deps_lists(&out);
            Ok(())
        }
    }
}

/// Print a dependency result's two lists.
fn print_deps_lists(out: &links::DepsOut) {
    println!("blocked_by: [{}]", out.blocked_by.join(", "));
    println!("blocks: [{}]", out.blocks.join(", "));
}

/// `doc frontmatter`: frontmatter field edits. The doc is re-read, the
/// mutation runs in memory on the frontmatter mapping (`serde_yaml`
/// re-serializes and quotes values that need it), and the result is
/// written through the same write path as `doc edit` — the auto pair
/// (`updated` and the `## History` entry) moves with content changes
/// only. The body is byte-identical; a no-op write touches nothing.
#[expect(
    clippy::too_many_lines,
    reason = "one match arm per frontmatter verb keeps the porcelain dispatch auditable"
)]
fn cmd_doc_frontmatter(command: DocFrontmatterCommands) -> anyhow::Result<()> {
    match command {
        DocFrontmatterCommands::Get { params } => {
            let P::DocFrontmatterGetParams { id, field } = params;
            let vault = vault_from_cwd()?;
            let doc = doc::read_doc(&vault, &id)?;
            if let Some(value) = doc
                .doc
                .frontmatter
                .as_ref()
                .and_then(|fm| fm.get(Value::String(field.clone())))
            {
                println!("{}", parse::render_frontmatter_value(value));
            } else {
                // An absent field prints a loud marker — silent-empty
                // output is indistinguishable from an empty-string value
                // for grep-driven agents.
                println!("{field}: <absent>");
            }
            // Print the SHA-256 token.
            println!("version: {}", doc.version());
            Ok(())
        }
        DocFrontmatterCommands::Set { params } => {
            let P::DocFrontmatterSetParams {
                id,
                expect_version,
                field,
                value,
                string,
            } = params;
            let vault = vault_from_cwd()?;
            let value = read_codeblock_content(&value)?;
            // Both frontends desugar into ONE typed element op through
            // THE shared seam — validation collapses to its single site
            // (`ElementOp::prepare_text`); the porcelain output stays
            // byte-stable via the report's detail lines.
            let op = ElementOp::FrontmatterSet(FrontmatterSetOp {
                field,
                value,
                string: Some(string),
            });
            let outcome = element_edit(&vault, &id, &expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
        DocFrontmatterCommands::SetJson { params } => {
            let P::DocFrontmatterSetJsonParams {
                id,
                expect_version,
                json,
            } = params;
            let vault = vault_from_cwd()?;
            let json = read_codeblock_content(&json)?;
            // Routed through the shared element-op seam (reserved-key
            // guards live at the single site).
            let op = ElementOp::FrontmatterSetJson(FrontmatterSetJsonOp { json });
            let outcome = element_edit(&vault, &id, &expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
        DocFrontmatterCommands::Remove { params } => {
            let P::DocFrontmatterRemoveParams {
                id,
                expect_version,
                field,
            } = params;
            let vault = vault_from_cwd()?;
            // Routed through the shared element-op seam.
            let op = ElementOp::FrontmatterRemove(FrontmatterRemoveOp { field });
            let outcome = element_edit(&vault, &id, &expect_version, &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            println!("version: {}", outcome.result.version);
            if outcome.result.changed {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
        DocFrontmatterCommands::List { params } => {
            let P::DocRefParams { id } = params;
            let vault = vault_from_cwd()?;
            let doc = doc::read_doc(&vault, &id)?;
            if let Some(frontmatter) = doc.doc.frontmatter.as_ref() {
                for (key, value) in frontmatter {
                    let key = parse::render_frontmatter_value(key);
                    let rendered = parse::render_frontmatter_value(value);
                    // Multi-line values (lists, maps, block scalars) keep
                    // their indentation under the `key:` prefix.
                    if rendered.contains('\n') {
                        println!("{key}:");
                        for line in rendered.lines() {
                            println!("  {line}");
                        }
                    } else {
                        println!("{key}: {rendered}");
                    }
                }
            }
            Ok(())
        }
    }
}

/// Read `--content` from its argument: `-` reads stdin, anything else is
/// the content itself.
fn read_codeblock_content(content: &str) -> anyhow::Result<String> {
    if content == "-" {
        let mut buffer = String::new();
        std::io::stdin().read_to_string(&mut buffer)?;
        Ok(buffer)
    } else {
        Ok(content.to_string())
    }
}

/// Run an element-op batch through THE shared core seam: both
/// frontends hit the same single-site validation and persistence path.
/// Rejections surface as anyhow errors whose text is
/// the structured rejection (summary + one failure row per op), so CLI
/// diagnostics keep naming reasons and guidance.
///
/// # Errors
///
/// [`nask_core::unified::UnifiedEditError::Rejected`] renders its verdict table; every other
/// seam error propagates via its `Display`.
fn element_edit(
    vault: &Vault,
    reference: &str,
    expect_version: &str,
    ops: &[ElementOp],
) -> anyhow::Result<nask_core::unified::ElementEditOutcome> {
    // `--expect-version -` reads the token from stdin (one line) — the
    // same transport rule the unified `edit` face applies, so the
    // porcelain families honour it too.
    let expect_version = read_expect_version(expect_version)?;
    // The CLI element porcelain prints verdict details, not the whole
    // document — the response text policy stays at its MCP default
    // (`include_text: false`).
    nask_core::unified::edit_elements(vault, reference, &expect_version, ops, false, false).map_err(
        |error| {
            // A move that wrote before it failed is a partial effect, in
            // the same porcelain the rename face uses: never a rejection.
            if let Some(partial) = partial_move_of(&error) {
                print_partial_move(vault, partial);
                return anyhow::anyhow!("{}", partial.notice());
            }
            match error {
                nask_core::unified::UnifiedEditError::Rejected(rejection) => {
                    anyhow::anyhow!("{}", rejection.error)
                }
                other => anyhow::anyhow!("{other}"),
            }
        },
    )
}

/// Render the `doc codeblock list` table: index, language, line range
/// (with an `(open)` marker for unterminated blocks).
fn print_codeblock_table(blocks: &[codeblock::CodeBlock]) {
    let headers = ["index", "lang", "lines"];
    let rows: Vec<[String; 3]> = blocks
        .iter()
        .map(|block| {
            let lines = if block.closed {
                format!("{}-{}", block.start_line, block.end_line)
            } else {
                format!("{}-{} (open)", block.start_line, block.end_line)
            };
            [block.index.to_string(), block.lang.clone(), lines]
        })
        .collect();
    let widths: [usize; 3] = std::array::from_fn(|col| {
        rows.iter()
            .map(|row| row[col].width())
            .chain(std::iter::once(headers[col].width()))
            .max()
            .unwrap_or(0)
    });
    print_row(&headers.map(str::to_string), &widths);
    for row in &rows {
        print_row(row, &widths);
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "explain, scope filtering, and result printing form one query pipeline"
)]
#[expect(
    clippy::unnecessary_wraps,
    reason = "handler signature stays uniform with the other fallible command handlers"
)]
fn cmd_query(params: &QueryParams<'_>) -> anyhow::Result<()> {
    // rg-style exit codes: 0 = matches found, 1 = no matches, 2 = error.

    // Reject limit = 0 early to avoid tantivy panic.
    if params.limit == 0 {
        eprintln!("Error: --limit must be at least 1");
        std::process::exit(nask::EXIT_ERROR);
    }

    // If --explain, print the parsed DSL structure and exit (no search).
    if params.explain {
        match nask_core::query::explain_query(params.query) {
            Ok(explanation) => {
                println!("{explanation}");
                return Ok(());
            }
            Err(error) => {
                eprintln!("Error: {error}");
                std::process::exit(nask::EXIT_ERROR);
            }
        }
    }

    let search = (|| -> anyhow::Result<(Vec<index::SearchHit>, usize)> {
        use tantivy::Term;
        use tantivy::query::{BooleanQuery, Occur, TermQuery};
        use tantivy::schema::IndexRecordOption;

        let vault = vault_from_cwd()?;
        let auto = vault.index_auto()?;
        let report = index::rebuild_per_policy(&vault, auto)?;
        if !auto && index::needs_rebuild(&vault) && index::Index::open(&vault)?.is_some() {
            eprintln!(
                "index: stale (auto-indexing is off; run nask vault index rebuild to rebuild)"
            );
        }
        if !report.skipped.is_empty() {
            eprintln!(
                "index: skipped {} unparseable file(s) — results may be incomplete",
                report.skipped.len()
            );
            for (path, _) in &report.skipped {
                eprintln!(
                    "index: skipped {}",
                    nask_core::graph::vault_relative_path(&vault, path)
                );
            }
        }
        let index =
            index::Index::open(&vault)?.ok_or_else(|| anyhow::anyhow!("index is not built"))?;

        // Parse the DSL query string into an AST.
        let expr = nask_core::query::parse_query(params.query)
            .map_err(|error| anyhow::anyhow!("{error}"))?;

        // Compile to a tantivy Query.
        let user_query =
            nask_core::query::compile_query(&expr, &index.tantivy_index, &index.fields)
                .map_err(|error| anyhow::anyhow!("{error}"))?;

        // Apply scope filter (Docs/Issues/All) on top of the user's query.
        let mut clauses: Vec<(Occur, Box<dyn tantivy::query::Query>)> =
            vec![(Occur::Must, user_query)];
        match params.scope {
            SearchScope::All => {}
            SearchScope::Docs => clauses.push((
                Occur::MustNot,
                Box::new(TermQuery::new(
                    Term::from_field_text(index.fields.doc_type, "issue"),
                    IndexRecordOption::Basic,
                )),
            )),
            SearchScope::Issues => clauses.push((
                Occur::Must,
                Box::new(TermQuery::new(
                    Term::from_field_text(index.fields.doc_type, "issue"),
                    IndexRecordOption::Basic,
                )),
            )),
        }
        let scoped_query = BooleanQuery::new(clauses);

        let reader = index.tantivy_index.reader()?;
        let searcher = reader.searcher();
        let (top, total) = searcher.search(
            &scoped_query,
            &(
                tantivy::collector::TopDocs::with_limit(params.limit).order_by_score(),
                tantivy::collector::Count,
            ),
        )?;
        let mut hits = Vec::with_capacity(top.len());
        for (score, doc_address) in top {
            let doc: tantivy::TantivyDocument = searcher.doc(doc_address)?;
            hits.push(index::SearchHit {
                path: std::path::PathBuf::from(stored_str(&doc, index.fields.path)),
                title: stored_str(&doc, index.fields.title),
                doc_type: stored_str(&doc, index.fields.doc_type),
                status: stored_opt_str(&doc, index.fields.status),
                archived: stored_str(&doc, index.fields.archived) == "true",
                score,
            });
        }
        Ok((hits, total))
    })();
    let (hits, total) = match search {
        Ok(found) => found,
        Err(error) => {
            eprintln!("Error: {error:?}");
            std::process::exit(nask::EXIT_ERROR);
        }
    };
    let truncated = total > hits.len();
    if hits.is_empty() {
        if params.json {
            print_json(&QueryResult {
                hits: Vec::new(),
                limit: params.limit,
                truncated,
                total,
            });
        } else if !params.quiet {
            println!("(no matches)");
        }
        std::process::exit(nask::EXIT_NEGATIVE);
    }
    if params.json {
        print_json(&QueryResult {
            hits: hits
                .iter()
                .map(|hit| QueryHit {
                    path: hit.path.display().to_string(),
                    title: hit.title.clone(),
                    doc_type: hit.doc_type.clone(),
                    status: hit.status.clone(),
                    archived: hit.archived,
                })
                .collect(),
            limit: params.limit,
            truncated,
            total,
        });
    } else {
        print_hit_table(&hits);
    }
    Ok(())
}

/// Read a stored tantivy field as a String (empty when absent).
fn stored_str(doc: &tantivy::TantivyDocument, field: tantivy::schema::Field) -> String {
    doc.get_first(field)
        .and_then(|value| tantivy::schema::Value::as_str(&value))
        .map_or_default(str::to_string)
}

/// Read a stored tantivy field as an `Option<String>`.
fn stored_opt_str(doc: &tantivy::TantivyDocument, field: tantivy::schema::Field) -> Option<String> {
    doc.get_first(field)
        .and_then(|value| tantivy::schema::Value::as_str(&value))
        .map(str::to_string)
}

/// Parameters of one scoped DSL query — shared by `nask search`
/// (whole vault), `nask doc query` (docs only), and `nask issue query`
/// (issues only). Filters (type, status, etc.) are expressed in the DSL
/// string (`type:adr status:draft`), not as CLI flags.
struct QueryParams<'a> {
    scope: SearchScope,
    limit: usize,
    quiet: bool,
    json: bool,
    explain: bool,
    query: &'a str,
}

/// Print a value as compact JSON on stdout (the only stdout output of a
/// `--json` command; logs and errors stay on stderr).
fn print_json<T: serde::Serialize>(value: &T) {
    println!("{}", serde_json::to_string(value).unwrap_or_default());
}

/// The MCP `DocSummary` shape: id, path, the reported type and status —
/// the title is the display title (frontmatter → first H1 → stem), so
/// a title-less doc never renders an empty title in `doc list --json`,
/// and a registered file reports the entry's declared type and carries no
/// id or status of the file's own.
fn doc_summary(vault: &Vault, register: &doc::DocRegister, doc: &doc::Doc) -> DocSummary {
    DocSummary {
        id: register.reported_id(doc).unwrap_or_default(),
        path: nask_core::graph::vault_relative_path(vault, &doc.path),
        doc_type: register.reported_type(doc),
        title: doc::display_title(doc),
        status: register.reported_status(doc),
        // The CLI surfaces artifact findings on stderr after writes
        // (`warn_lint_findings`); list/show summaries stay
        // lint-free.
        warnings: Vec::new(),
        warnings_count: 0,
        warnings_truncated: false,
    }
}

/// The MCP `DocDetail` shape: the summary plus the markdown body — the
/// title is the display title (frontmatter → first H1 → stem), so
/// `doc show --json` never renders an empty title for a title-less doc.
/// The `expect_version` is the SHA-256 token of the doc's current bytes
/// so the caller can thread it into a subsequent mutating call without
/// re-reading. The threaded comments ride the same `DocComment` shape
/// the issue side serves.
///
/// A register entry is served the way `read` serves it: its authored
/// `## Comments` heading is ordinary content and never a parsed thread,
/// its id and status are absent, the type is the entry's declared one, and
/// `source` reports the register — the same report the `read` `meta` view
/// serves.
fn doc_detail(vault: &Vault, doc: &doc::Doc) -> anyhow::Result<DocDetail> {
    let registered =
        target::context_for_path(vault, target::TargetKind::ImportedDoc, &doc.path).is_registered();
    Ok(DocDetail {
        id: doc::reported_id(vault, doc),
        path: nask_core::graph::vault_relative_path(vault, &doc.path),
        doc_type: doc::reported_type(vault, doc),
        title: doc::display_title(doc),
        status: doc::reported_status(registered, doc),
        body: doc.doc.body.clone(),
        comments: if registered {
            Vec::new()
        } else {
            comment::comments(&doc.doc.body)?
        },
        source: if registered {
            MetaSource::Register
        } else {
            MetaSource::Frontmatter
        },
        version: doc.version(),
    })
}

/// The MCP `IssueSummary` shape, with hierarchy fields computed from the
/// machine and the full issue set.
fn issue_summary(
    issue: &issue::Issue,
    machine: &TypeMachine,
    hierarchy: &hierarchy::Hierarchy,
) -> IssueSummary {
    IssueSummary {
        id: issue.id.clone(),
        title: issue.title.clone(),
        r#type: issue.r#type.clone(),
        parent: issue.parent.clone(),
        child_count: hierarchy.child_count(&issue.id),
        progress: hierarchy::rollup_for(hierarchy, issue, machine).map(|rollup| RollupProgress {
            done: rollup.closed,
            total: rollup.total,
        }),
        status: issue.status.to_string(),
        priority: issue.priority,
        labels: issue.labels.clone(),
        created_at: issue.created_at.clone(),
        updated_at: issue.updated_at.clone(),
        subtasks: subtask::subtasks(&issue.body).map(|items| SubtaskRollup {
            done: items.len() - subtask::unchecked_count(&items),
            total: items.len(),
        }),
        // The SHA-256 token of the issue's current rendered bytes.
        version: issue.version(),
        warnings: Vec::new(),
        warnings_count: 0,
        warnings_truncated: false,
    }
}

/// The `issue show --json` shape: the shared [`IssueSummary`] DTO — the
/// SAME serializer the MCP issue tools return as structuredContent —
/// plus the CLI-only `body` / `comments` and the dynamic `--links`
/// payload under the same keys `issue links --json` and the `read`
/// `view: commits` face use. Built from [`issue_summary`] so the two
/// surfaces cannot drift.
#[derive(serde::Serialize)]
struct IssueDetailJson {
    #[serde(flatten)]
    summary: IssueSummary,
    /// The description body (CLI-only: the MCP surface reads it via the
    /// `read` tool).
    body: String,
    /// The threaded `## Comments` entries.
    comments: Vec<comment::DocComment>,
    /// Commits whose messages reference this issue (`--links`), in the
    /// same shape the `read` `view: commits` face returns.
    #[serde(skip_serializing_if = "Option::is_none")]
    linked_commits: Option<Vec<nask_core::git_links::LinkedCommit>>,
    /// True when the `--links` commit walk was truncated.
    #[serde(skip_serializing_if = "Option::is_none")]
    links_truncated: Option<bool>,
}

fn issue_detail(
    issue: &issue::Issue,
    machine: &TypeMachine,
    hierarchy: &hierarchy::Hierarchy,
) -> IssueDetailJson {
    IssueDetailJson {
        summary: issue_summary(issue, machine, hierarchy),
        body: issue.body.clone(),
        comments: issue.comments.clone(),
        linked_commits: None,
        links_truncated: None,
    }
}

/// The JSON body of `doc list --json`.
fn print_doc_list_json(vault: &Vault, doc_type: Option<&str>) -> anyhow::Result<()> {
    let register = doc::DocRegister::load(vault);
    let report = doc::list_docs_with_register(vault, &register, doc_type)?;
    let total = report.docs.len();
    print_json(&DocListResult {
        docs: report
            .docs
            .iter()
            .map(|doc| doc_summary(vault, &register, doc))
            .collect(),
        unimported: report
            .unimported
            .iter()
            .map(|entry| UnimportedDocSummary {
                id: entry.id.clone(),
                path: nask_core::graph::vault_relative_path(vault, &entry.path),
                title: entry.title.clone(),
                reason: entry.reason.clone(),
            })
            .collect(),
        errors: report
            .errors
            .iter()
            .map(|(path, message)| DocListError {
                path: nask_core::graph::vault_relative_path(vault, path),
                message: message.clone(),
            })
            .collect(),
        // The CLI listing is unbounded and has no offset: the effective
        // window equals the pre-window total.
        page: PageInfo::new(total, 0, total),
    });
    Ok(())
}

/// `nask vault validate [paths] [--json] [--findings-only] [--schema-only]`:
/// schema validation plus the lint report, through the shared core runner
/// both faces use.
///
/// `validate` is the AGGREGATE validity gate — exit 0 = no schema
/// violations and no lint findings, 1 = at least one violation or
/// finding, 2 = error — and its human
/// output states the findings when they exist. `--schema-only` restores
/// the schema-only gate (findings stay reported); `--findings-only`
/// keeps its JSON pruning meaning.
fn cmd_validate(
    paths: &[PathBuf],
    json: bool,
    findings_only: bool,
    schema_only: bool,
) -> anyhow::Result<()> {
    let vault = vault_from_cwd()?;
    let options = nask_core::validate::ValidateOptions {
        paths,
        findings_only,
    };
    let run = match nask_core::validate::validate_run(&vault, &options) {
        Ok(run) => run,
        Err(error) => {
            eprintln!("Error: {error}");
            std::process::exit(nask::EXIT_ERROR);
        }
    };

    // The aggregate channel: a file report that is not clean (findings or
    // a failing block) gates under the aggregate contract (the `lint`
    // exit convention, warnings included).
    let with_findings = run
        .findings
        .iter()
        .filter(|report| !report.is_clean())
        .count();
    let gate_failed = !run.violations.is_empty() || (!schema_only && with_findings > 0);
    // A call that names `paths` is the canonical uncapped report;
    // the whole-vault default is a summary plus a capped sample.
    let scoped = !paths.is_empty();

    if json {
        // The SAME envelope as the MCP `validate` tool's structured
        // content (`nask_api::ValidateResult`), so both faces serialize
        // one shape. `--json` is the uncapped canonical report — the
        // sample cap stays on the default (human) path only.
        print_json(&ValidateResult::from_run(run, true));
    } else {
        for violation in &run.violations {
            eprintln!("{violation}");
        }
        // The human line must agree with the exit code — findings are
        // stated (the same rows `vault lint` prints). The unscoped
        // default prints at most `SAMPLE_CAP` non-clean reports with a
        // truncation pointer; the scoped call prints every row.
        let (findings_shown, blocks_shown) = if scoped {
            print_lint_report_rows(&run.findings)
        } else {
            let sample: Vec<FileReport> = run
                .findings
                .iter()
                .filter(|report| !report.is_clean())
                .take(nask_api::validate::SAMPLE_CAP)
                .cloned()
                .collect();
            let omitted = with_findings.saturating_sub(sample.len());
            let shown = print_lint_report_rows(&sample);
            if omitted > 0 {
                eprintln!(
                    "… {omitted} more file(s) with findings omitted — pass a path to scope the \
                     check, or use --json (optionally --findings-only) for the full report"
                );
            }
            shown
        };
        if run.violations.is_empty() && findings_shown == 0 && blocks_shown == 0 {
            // The count spans docs AND issues — the umbrella noun is
            // "notes" (AGENTS.md: "Notes and issues live as plain
            // Markdown in one vault"), never the ambiguous "docs".
            println!("All {} notes validated", run.validated);
        } else {
            println!(
                "{} notes checked: {} violation(s), {with_findings} file(s) with findings \
                 ({findings_shown} finding(s), {blocks_shown} block failure(s))",
                run.validated,
                run.violations.len()
            );
        }
    }
    if gate_failed {
        std::process::exit(nask::EXIT_NEGATIVE);
    }
    Ok(())
}

/// The JSON body of `nask vault lint --json`: the lint payload rides
/// the SAME keys as the MCP
/// `validate` tool's [`nask_api::validate::ValidateResult`]
/// (`validated`/`violations`/`findings`) so both faces serialize one
/// envelope policy; the CLI-only exit-code counters ride alongside.
///
/// `violations` is always empty here: standalone lint reports schema
/// findings inside each file report — the separate
/// mandatory-field/schema violation list is the `validate` command's
/// (and the `validate` tool's) own channel.
#[derive(serde::Serialize)]
struct LintJsonResult {
    /// Number of files checked (same key/semantics as `ValidateResult`).
    validated: usize,
    /// Schema violations outside the per-file reports (always empty on
    /// the lint face; see the struct docs).
    violations: Vec<String>,
    /// Per-file reports (findings + block validation), for every checked
    /// file — clean files included (same key as `ValidateResult`).
    findings: Vec<FileReport>,
    /// Files with no findings and no failing blocks (CLI exit-code
    /// counter).
    clean: usize,
    /// Files with at least one finding or failing block (CLI exit-code
    /// counter).
    with_findings: usize,
}

/// `nask vault lint [paths] [--json]`: markdown rules (rumdl),
/// embedded block validation, and nask-native checks over the vault or
/// specific files. Exit codes mirror `query`: 0 = clean, 1 = findings,
/// 2 = error.
#[expect(
    clippy::unnecessary_wraps,
    reason = "handler signature stays uniform with the other fallible command handlers"
)]
fn cmd_lint(paths: &[PathBuf], json: bool) -> anyhow::Result<()> {
    let run = (|| -> anyhow::Result<Vec<FileReport>> {
        let vault = vault_from_cwd()?;
        let schema = doc::load_schema(&vault)?;
        let rules = lint::vault_markdown_rules(&vault);
        let (graph, machine, layout, issues, trashed, links) = lint::lint_context(&vault)?;

        // The vault `.rumdl.toml` `[global]` `exclude` globs gate the
        // RUMDL markdown rules (applied per-file in `lint_file`,
        // mirroring `rumdl check`), never the walk itself — excluded
        // files still get the nask-native checks and block validation,
        // so hygiene debt in excluded subtrees stays visible. Target
        // resolution is the ONE shared seam (`resolve_targets`), so
        // `validate` and `lint` cannot drift on scoping, containment, or
        // not-found handling.
        let targets = lint::resolve_targets(&vault, paths)?;

        let input = lint::LintInput {
            vault: &vault,
            placement: nask_core::config::PlacementTable::load(&vault),
            register: nask_core::target::RegisterSnapshot::load(&vault),
            schema: &schema,
            conformance: &vault.conformance_config(),
            doc_sections: &vault.doc_sections_config()?,
            rules: &rules,
            graph: &graph,
            machine: machine.as_ref(),
            layout: &layout,
            issues: &issues,
            trashed: &trashed,
            links: &links,
            blocks_mode: vault.lint_blocks_mode()?,
        };
        let mut reports = Vec::new();
        for path in targets {
            match lint::lint_file(&input, &path) {
                Ok(report) => reports.push(report),
                Err(error) => eprintln!("lint: {error}"),
            }
        }
        // Full-vault runs also validate the JSONL archive: one synthetic
        // report per archive file, `ARCHIVE` findings per bad line / stale
        // effective record.
        if paths.is_empty() {
            reports.extend(lint::archive_reports(&vault)?);
            nask_core::validate::merge_managed_path_reports(&mut reports, &vault);
        }
        Ok(reports)
    })();

    let reports = match run {
        Ok(reports) => reports,
        Err(error) => {
            eprintln!("Error: {error:?}");
            std::process::exit(nask::EXIT_ERROR);
        }
    };

    let clean = reports.iter().filter(|r| r.is_clean()).count();
    let with_findings = reports.len() - clean;
    if json {
        print_json(&LintJsonResult {
            validated: reports.len(),
            violations: Vec::new(),
            findings: reports,
            clean,
            with_findings,
        });
    } else {
        let (findings_shown, blocks_shown) = print_lint_report_rows(&reports);
        if findings_shown == 0 && blocks_shown == 0 {
            println!("lint: {} file(s) checked, all clean", reports.len());
        } else {
            println!(
                "lint: {} file(s) checked, {with_findings} file(s) with findings ({findings_shown} finding(s), {blocks_shown} block failure(s))",
                reports.len()
            );
        }
    }
    if with_findings > 0 {
        std::process::exit(nask::EXIT_NEGATIVE);
    }
    Ok(())
}

/// The rows of one failing block: the `BLOCK` line plus its strict-mode
/// diagnostic rows — one formatter shared by the validate table
/// (stdout) and the post-write surfacing (stderr), so the two cannot
/// drift.
fn block_rows(path: &str, block: &nask_core::lint_block::BlockFinding) -> Vec<String> {
    let mut rows = vec![format!(
        "{}  BLOCK  error  {}-{}  {}",
        path,
        block.start_line,
        block.end_line,
        block
            .message
            .as_deref()
            .unwrap_or("block failed validation")
    )];
    for diagnostic in &block.diagnostics {
        rows.push(format!(
            "{}  {}  {}  {}:{}  {}",
            path,
            diagnostic.rule,
            match diagnostic.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
            },
            diagnostic.line,
            diagnostic.column,
            diagnostic.message
        ));
    }
    rows
}

/// Print the finding and failing-block rows of a lint report set, one row
/// per line; returns `(findings_shown, blocks_shown)`. The ONE human
/// renderer for both `vault lint` and the aggregate `vault validate`
/// report, so the two faces cannot drift.
fn print_lint_report_rows(reports: &[FileReport]) -> (usize, usize) {
    let mut findings_shown = 0usize;
    let mut blocks_shown = 0usize;
    for report in reports {
        for finding in &report.findings {
            findings_shown += 1;
            print_finding_row(report, finding);
        }
        for block in &report.blocks {
            if block.pass {
                continue;
            }
            blocks_shown += 1;
            for row in block_rows(&report.path, block) {
                println!("{row}");
            }
        }
    }
    (findings_shown, blocks_shown)
}

/// Print one finding as a table row: path, rule, severity, line:column,
/// message.
fn print_finding_row(report: &FileReport, finding: &Finding) {
    println!(
        "{}  {}  {}  {}:{}  {}",
        report.path,
        finding.rule,
        match finding.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        },
        finding.line,
        finding.column,
        finding.message
    );
}

/// `nask vault fmt [paths] [flags]`: fix-based markdown formatting over
/// the vault or specific files.
///
/// Exit codes: 0 = clean (or every changed file written), 1 = changes
/// pending in check mode or conflicts, 2 = error. `--diff` implies
/// `--check`, and `--dry-run` is an alias of `--check`.
#[expect(
    clippy::unnecessary_wraps,
    reason = "handler signature stays uniform with the other fallible command handlers"
)]
fn cmd_fmt(paths: &[PathBuf], options: &fmt::FmtOptions, json: bool) -> anyhow::Result<()> {
    let check = options.check;
    let diff = options.keep_text;
    let run = (|| -> anyhow::Result<fmt::FmtReport> {
        let vault = vault_from_cwd()?;
        fmt::format_vault(&vault, paths, options).map_err(Into::into)
    })();

    let report = match run {
        Ok(report) => report,
        Err(error) => {
            eprintln!("Error: {error:?}");
            std::process::exit(nask::EXIT_ERROR);
        }
    };

    if json {
        print_json(&FmtResult::from_report(&report, check));
    } else {
        for conflict in &report.conflicts {
            println!("{}  CONFLICT  {}", conflict.path, conflict.reason);
        }
        for file in report.files.iter().filter(|file| file.changed) {
            if diff && let (Some(before), Some(after)) = (&file.before, &file.after) {
                print!("{}", fmt::unified_diff(&file.path, before, after));
            }
            println!(
                "{}  {}",
                file.path,
                if file.wrote { "fixed" } else { "would fix" }
            );
        }
        if check {
            println!(
                "fmt: {} file(s) checked, {} would change, {} conflict(s) (nothing written)",
                report.checked,
                report.changed,
                report.conflicts.len()
            );
        } else {
            println!(
                "fmt: {} file(s) checked, {} changed, {} written, {} conflict(s)",
                report.checked,
                report.changed,
                report.written,
                report.conflicts.len()
            );
        }
    }

    if (check && report.changed > 0) || !report.conflicts.is_empty() {
        std::process::exit(nask::EXIT_NEGATIVE);
    }
    Ok(())
}

/// Render one payload warning on stderr in the frozen format:
/// `warning: <path>:<line>:<col>: <rule> <message> (fix: <token>)`.
fn print_warning(warning: &nask_core::warning::Warning) {
    eprintln!(
        "warning: {}:{}:{}: {} {} (fix: {})",
        warning.path,
        warning.line,
        warning.column,
        warning.rule,
        warning.message,
        warning.fix.as_str()
    );
}

/// The bounded artifact warnings of a just-written file — the cheap set
/// (schema, conformance, and markdown rules; no graph), the same set the
/// `--json` payloads carry. Best-effort: an unreadable file yields an
/// empty set.
fn file_warnings(vault: &Vault, path: &Path) -> nask_core::warning::BoundedWarnings {
    let Ok(text) = fs::read_to_string(path) else {
        return nask_core::warning::BoundedWarnings::default();
    };
    nask_core::warning::BoundedWarnings::new(nask_core::warning::cheap_warnings(vault, path, &text))
}

/// Run the cheap-set artifact checks over a just-written file and print
/// its warnings to stderr, plus any failing embedded-block row. Warn-only
/// by design: findings are RETURNED to the agent, never block
/// the save, and a clean file prints nothing.
fn warn_lint_findings(vault: &Vault, path: &Path) {
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let bounded = nask_core::warning::BoundedWarnings::new(nask_core::warning::cheap_warnings(
        vault, path, &text,
    ));
    for warning in &bounded.warnings {
        print_warning(warning);
    }
    if bounded.truncated {
        eprintln!(
            "warning: {} more finding(s) omitted — run nask vault validate for the full report",
            bounded.count - bounded.warnings.len()
        );
    }
    // Embedded-block failures keep their own row (the `vault validate`
    // BLOCK render, on stderr here): the block channel is a single-file,
    // graph-free check, so a write still surfaces "this block will not
    // render" beside the demoted artifact warnings.
    for block in nask_core::lint_block::validate_blocks_in_mode(
        &text,
        // Best-effort like the rest of this helper: an unknown
        // lint.blocks value rides the heuristic default silently
        // (validate/doctor surface the config error).
        vault.lint_blocks_mode().unwrap_or_default(),
    ) {
        if block.pass {
            continue;
        }
        let display = nask_core::graph::vault_relative_path(vault, path);
        for row in block_rows(&display, &block) {
            eprintln!("{row}");
        }
    }
}
/// `nask vault doctor [--json]` / `nask vault doctor fix [...]`: the
/// shared doctor run (`nask_core::doctor`) rendered for the terminal or
/// `--json`.
///
/// Exit contract (R5): 0 = healthy (no findings remain after a fix run),
/// 1 = findings remain, 2 = error (including a missing vault). A dry run
/// exits on the projection: findings a planned repair would remove do
/// not fail the run.
#[expect(
    clippy::unnecessary_wraps,
    reason = "handler signature stays uniform with the other fallible command handlers"
)]
fn cmd_vault_doctor(json: bool, command: Option<VaultDoctorCommands>) -> anyhow::Result<()> {
    let vault = match vault_from_cwd() {
        Ok(vault) => vault,
        Err(error) => {
            eprintln!("vault: missing ({error})");
            std::process::exit(nask::EXIT_ERROR);
        }
    };
    let (fix, paths, only, dry_run, skeleton_only, json) = match command {
        None => (false, Vec::new(), Vec::new(), false, false, json),
        Some(VaultDoctorCommands::Fix {
            paths,
            only,
            dry_run,
            skeleton_only,
            json,
        }) => (
            true,
            paths,
            only.into_iter()
                .map(DoctorAreaChoice::into_area)
                .collect::<Vec<_>>(),
            dry_run,
            skeleton_only,
            json,
        ),
    };
    let annotations = tool_annotations_for_cli();
    let options = nask_core::doctor::DoctorOptions {
        paths: &paths,
        only: &only,
        fix,
        dry_run,
        skeleton_only,
        annotations: &annotations,
    };
    let run = match nask_core::doctor::doctor_run(&vault, &options) {
        Ok(run) => run,
        Err(error) => {
            eprintln!("Error: {error}");
            std::process::exit(nask::EXIT_ERROR);
        }
    };
    if json {
        print_json(&DoctorResult::from_run(&run));
    } else {
        use nask_core::doctor::DoctorEventKind;
        for event in &run.events {
            match event.kind {
                DoctorEventKind::Check { healthy: true, .. } | DoctorEventKind::Repair => {
                    for line in &event.lines {
                        println!("{line}");
                    }
                }
                DoctorEventKind::Check { healthy: false, .. } => {
                    // The index staleness hint is a diagnostic line, not a
                    // findings row: it keeps stdout like the
                    // pre-consolidation doctor output (the same hint text
                    // `vault info` prints).
                    for line in &event.lines {
                        if event.id == "index" {
                            println!("{line}");
                        } else {
                            eprintln!("{line}");
                        }
                    }
                }
            }
        }
    }
    if run.healthy {
        if !json {
            println!("health: ok");
        }
        Ok(())
    } else {
        std::process::exit(nask::EXIT_NEGATIVE);
    }
}

/// `reindex`: force a rebuild of the derived full-text
/// index and report the document count and elapsed time. `--json`
/// serializes the same DTO the MCP `reindex` tool returns (parity by
/// construction).
fn cmd_reindex(json: bool) -> anyhow::Result<()> {
    let vault = vault_from_cwd()?;
    let report = reindex::reindex(&vault)?;
    let result = ReindexResult {
        documents: report.documents,
        duration_ms: report.duration_ms,
        skipped: report
            .skipped
            .iter()
            .map(|(path, _)| nask_core::graph::vault_relative_path(&vault, path))
            .collect(),
    };
    if json {
        print_json(&result);
        return Ok(());
    }
    println!(
        "reindexed {} document(s) in {} ms",
        result.documents, result.duration_ms
    );
    if !result.skipped.is_empty() {
        eprintln!(
            "index: skipped {} unparseable file(s) — results may be incomplete",
            result.skipped.len()
        );
        for path in &result.skipped {
            eprintln!("index: skipped {path}");
        }
    }
    Ok(())
}

/// Validate one file against the schema, inferring its doc type from the
/// frontmatter `type` or the containing directory. Issue files always
/// validate as doc type `issue`: their frontmatter `type` is the issue
/// type (task, bug, ...), not a doc type.
fn validate_file(vault: &Vault, schema: &DocSchema, path: &Path) -> Result<(), String> {
    let text = fs::read_to_string(path).map_err(|error| {
        format!(
            "{}: io error: {error}",
            nask_core::graph::vault_relative_path(vault, path)
        )
    })?;
    let document = Document::parse(&text).map_err(|error| {
        format!(
            "{}: parse error: {error}",
            nask_core::graph::vault_relative_path(vault, path)
        )
    })?;
    let frontmatter = document.frontmatter.as_ref();
    let declared = frontmatter
        .and_then(|fm| fm.get(Value::String("type".to_string())))
        .and_then(Value::as_str);
    let doc_type = if normalize_verbatim(path).starts_with(normalize_verbatim(&vault.issues_dir()))
    {
        "issue"
    } else {
        declared.unwrap_or("doc")
    };
    let empty = Mapping::new();
    let frontmatter = frontmatter.unwrap_or(&empty);
    schema::validate_doc(schema, doc_type, frontmatter).map_err(|error| {
        format!(
            "{}: {error}",
            nask_core::graph::vault_relative_path(vault, path)
        )
    })
}

fn print_doc_list(vault: &Vault, doc_type: Option<&str>) -> anyhow::Result<()> {
    let register = doc::DocRegister::load(vault);
    let report = doc::list_docs_with_register(vault, &register, doc_type)?;
    if report.docs.is_empty() && report.unimported.is_empty() {
        match doc_type {
            Some(doc_type) => println!("(no docs of type {doc_type})"),
            None => println!("(no docs)"),
        }
        return Ok(());
    }
    if !report.docs.is_empty() {
        print_doc_table(&register, &report.docs);
    }
    // Unimported docs are list entries (stdout); parse errors are
    // problems (stderr) — neither aborts the listing.
    if !report.unimported.is_empty() {
        println!();
        print_unimported_table(vault, &report.unimported);
    }
    for (path, message) in &report.errors {
        eprintln!(
            "{}: {message}",
            nask_core::graph::vault_relative_path(vault, path)
        );
    }
    Ok(())
}

/// Render the unimported-doc table: ephemeral id, title, path, reason.
fn print_unimported_table(vault: &Vault, unimported: &[doc::UnimportedDoc]) {
    println!("Unimported (not nask docs yet; nask doc import converts them):");
    let headers = ["ID", "TITLE", "PATH", "REASON"];
    let rows: Vec<[String; 4]> = unimported
        .iter()
        .map(|entry| {
            [
                entry.id.clone(),
                entry.title.clone(),
                nask_core::graph::vault_relative_path(vault, &entry.path),
                entry.reason.clone(),
            ]
        })
        .collect();
    let widths: [usize; 4] = std::array::from_fn(|col| {
        rows.iter()
            .map(|row| row[col].width())
            .chain(std::iter::once(headers[col].width()))
            .max()
            .unwrap_or(0)
    });
    print_row(&headers.map(str::to_string), &widths);
    for row in &rows {
        print_row(row, &widths);
    }
}

fn print_doc_table(register: &doc::DocRegister, docs: &[Doc]) {
    let headers = ["ID", "TITLE", "TYPE", "STATUS"];
    let rows: Vec<[String; 4]> = docs
        .iter()
        .map(|n| {
            [
                register.reported_id(n).unwrap_or_default(),
                // The display title (frontmatter → H1 → stem), matching
                // the graph/index fallback order.
                doc::display_title(n),
                register.reported_type(n),
                register.reported_status(n).unwrap_or_default(),
            ]
        })
        .collect();
    let widths: [usize; 4] = std::array::from_fn(|col| {
        rows.iter()
            .map(|row| row[col].width())
            .chain(std::iter::once(headers[col].width()))
            .max()
            .unwrap_or(0)
    });
    print_row(&headers.map(str::to_string), &widths);
    for row in &rows {
        print_row(row, &widths);
    }
}

fn print_hit_table(hits: &[index::SearchHit]) {
    let headers = ["PATH", "TITLE", "TYPE"];
    let rows: Vec<[String; 3]> = hits
        .iter()
        .map(|hit| {
            // Archived hits carry their record location in the path
            // (`issues/.archive/closed.jsonl#<id>`) plus a visible
            // marker so compacted issues are distinguishable.
            let path = if hit.archived {
                format!("{} (archived)", hit.path.display())
            } else {
                hit.path.display().to_string()
            };
            [path, hit.title.clone(), hit.doc_type.clone()]
        })
        .collect();
    let widths: [usize; 3] = std::array::from_fn(|col| {
        rows.iter()
            .map(|row| row[col].width())
            .chain(std::iter::once(headers[col].width()))
            .max()
            .unwrap_or(0)
    });
    print_row(&headers.map(str::to_string), &widths);
    for row in &rows {
        print_row(row, &widths);
    }
}

/// Render one table row, padding every cell to its column's display width.
///
/// `format!("{:<width$}")` pads by character count, which misaligns CJK
/// and emoji (2 cells wide); explicit space padding keeps the columns at
/// identical display offsets.
fn print_row(cells: &[String], widths: &[usize]) {
    let mut line = String::new();
    for (col, cell) in cells.iter().enumerate() {
        if col > 0 {
            line.push_str("  ");
        }
        line.push_str(cell);
        line.push_str(&" ".repeat(widths[col].saturating_sub(cell.width())));
    }
    println!("{line}");
}

fn vault_from_cwd() -> anyhow::Result<Vault> {
    let cwd = std::env::current_dir()?;
    // NASK_VAULT pins the vault before cwd-walk discovery (CI-friendly).
    Vault::discover_with_env(&cwd).map_err(|error| match error {
        VaultError::NotFound => anyhow::anyhow!("no nask vault found — run nask init first"),
        other => anyhow::anyhow!("{other}"),
    })
}

/// `issue archive`: compact already-closed issue markdown
/// files into the JSONL closed archive through the shared core seam
/// ([`archive::archive_closed_issues`]). The scope is closed-only — a
/// named issue that is not closed is refused loudly by the core. The
/// `--json` output serializes the same DTO the MCP `issue_archive` tool
/// returns (parity by construction).
fn cmd_issue_archive(
    ids: &[String],
    closed_only: bool,
    dry_run: bool,
    json: bool,
) -> anyhow::Result<()> {
    let vault = vault_from_cwd()?;
    // `--closed-only` is the explicit spelling of the only supported
    // scope (nd parity: `nd archive --closed-only`); naming a non-closed
    // issue is refused by the core regardless of how it was spelled.
    let _ = closed_only;
    let report = archive::archive_closed_issues(&vault, ids, dry_run)?;
    let result = IssueArchiveResult {
        archived: report.archived,
        already_archived: report.already_archived,
        dry_run: report.dry_run,
    };
    if json {
        print_json(&result);
        return Ok(());
    }
    if result.dry_run {
        println!(
            "dry run: {} closed issue(s) would compact into the closed archive",
            result.archived.len()
        );
    } else {
        println!("archived {} closed issue(s)", result.archived.len());
    }
    for id in &result.archived {
        println!("  {id}");
    }
    for id in &result.already_archived {
        println!("already archived: {id}");
    }
    Ok(())
}

/// The `vault archive list` selection, captured as one value so the
/// command helper stays under the argument-count lint.
struct ArchiveListArgs {
    scope: archive::ArchiveScope,
    status: Option<String>,
    project: Option<String>,
    id: Option<String>,
    since: Option<String>,
    until: Option<String>,
    summary: bool,
    limit: Option<usize>,
    offset: Option<usize>,
    json: bool,
}

/// `nask vault archive ...`: the archive lifecycle dispatch (hydrate and
/// the read-only list/inspect/verify reports).
fn cmd_vault_archive(command: VaultArchiveCommands) -> anyhow::Result<()> {
    match command {
        VaultArchiveCommands::Hydrate {
            ids,
            force,
            if_missing,
            dry_run,
            json,
        } => cmd_vault_archive_hydrate(
            &ids,
            archive::HydrateOptions { force, if_missing },
            dry_run,
            json,
        ),
        VaultArchiveCommands::List {
            scope,
            status,
            project,
            id,
            since,
            until,
            summary,
            limit,
            offset,
            json,
        } => cmd_vault_archive_list(&ArchiveListArgs {
            scope: scope.into(),
            status,
            project,
            id,
            since,
            until,
            summary,
            limit,
            offset,
            json,
        }),
        VaultArchiveCommands::Inspect { id, json } => cmd_vault_archive_inspect(&id, json),
        VaultArchiveCommands::Verify { log, json } => {
            cmd_vault_archive_verify(log.as_deref(), json)
        }
    }
}

/// `vault archive hydrate`: materialize archived records back to
/// markdown from their parsed records. Exit 0 = hydrated (or planned with
/// `--dry-run`); 1 = every id already live with `--if-missing`;
/// 2 = refusal/error.
fn cmd_vault_archive_hydrate(
    ids: &[String],
    options: archive::HydrateOptions,
    dry_run: bool,
    json: bool,
) -> anyhow::Result<()> {
    let vault = vault_from_cwd()?;
    let report = archive::hydrate_issues(&vault, ids, &options, dry_run)?;
    let result = ArchiveHydrateResult::from_report(&vault, &report);
    if json {
        print_json(&result);
    } else {
        if result.dry_run {
            println!(
                "dry run: {} archived issue(s) would hydrate to markdown",
                result.hydrated.len()
            );
        } else {
            println!("hydrated {} archived issue(s)", result.hydrated.len());
        }
        for row in &result.hydrated {
            println!("  {} -> {}", row.id, row.path);
        }
        for id in &result.already_live {
            println!("already live: {id}");
        }
    }
    // The clean defined negative: every requested id was already live
    // (`--if-missing` re-run) — nothing to do.
    if result.hydrated.is_empty() && !result.already_live.is_empty() {
        std::process::exit(nask::EXIT_NEGATIVE);
    }
    Ok(())
}

/// `vault archive list`: the read-only effective-record listing (or the
/// per-file summary with `--summary`). Exit 0 = rows; 1 = no match;
/// 2 = error.
fn cmd_vault_archive_list(args: &ArchiveListArgs) -> anyhow::Result<()> {
    let vault = vault_from_cwd()?;
    let scope = args.scope;
    if args.summary {
        let stats = archive::archive_log_stats_in_scope(&vault, scope)?;
        let archive_config = vault
            .archive_config()
            .map_err(|error| anyhow::anyhow!("nask.yaml: {error}"))?;
        let markdown_issues = nask_core::vault::markdown_issue_count(&vault)?;
        let observability =
            archive::archive_observability(&vault, &archive_config, markdown_issues)?;
        let result = ArchiveSummaryResult::from_report(&vault, &stats, &observability);
        if args.json {
            print_json(&result);
        } else {
            for log in &result.logs {
                println!(
                    "{}: {} line(s), {} id(s), {} snapshot(s) ({} v2), {} delta(s), \
                     {} invalid, {} shadowed, dirty {:.2}",
                    log.path,
                    log.lines,
                    log.ids,
                    log.snapshots,
                    log.v2_snapshots,
                    log.deltas,
                    log.invalid,
                    log.shadowed,
                    log.dirty_ratio
                );
            }
            render_archive_block(&result.archive);
        }
        if result.logs.is_empty() {
            std::process::exit(nask::EXIT_NEGATIVE);
        }
        return Ok(());
    }
    let status = match args.status.as_deref() {
        Some(text) => Some(IssueStatus::from_str(text).map_err(|_| {
            let valid = nask_core::issue::ALL_STATUSES
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            anyhow::anyhow!("invalid status {text:?} (valid: {valid})")
        })?),
        None => None,
    };
    let filter = archive::ArchiveListFilter {
        scope,
        id: args.id.clone(),
        status,
        project: args.project.clone(),
        since: args.since.clone(),
        until: args.until.clone(),
    };
    let rows = archive::list_archive_records(&vault, &filter)?;
    let total = rows.len();
    if args.limit == Some(0) {
        anyhow::bail!("--limit must be at least 1");
    }
    let offset = args.offset.unwrap_or(0);
    let page: Vec<_> = rows
        .into_iter()
        .skip(offset)
        .take(args.limit.unwrap_or(usize::MAX))
        .collect();
    let result = ArchiveListResult::from_rows(&vault, &page, total);
    if args.json {
        print_json(&result);
    } else {
        for row in &result.rows {
            println!(
                "{}  {}  {}  {}  snap={} delta={}{}",
                row.id,
                row.status,
                row.updated_at,
                row.log,
                row.snapshots,
                row.deltas,
                if row.shadowed { "  (live)" } else { "" }
            );
        }
        println!(
            "archive: {} of {} record(s)",
            result.rows.len(),
            result.total
        );
    }
    if result.rows.is_empty() {
        std::process::exit(nask::EXIT_NEGATIVE);
    }
    Ok(())
}

/// `vault archive inspect`: one id's line-by-line provenance, digest, and
/// shadow state. Exit 0 = found; 1 = not found; 2 = error.
fn cmd_vault_archive_inspect(id: &str, json: bool) -> anyhow::Result<()> {
    let vault = vault_from_cwd()?;
    let Some(report) = archive::inspect_archived(&vault, id)? else {
        eprintln!("archive record not found: {id}");
        std::process::exit(nask::EXIT_NEGATIVE);
    };
    let result = ArchiveInspectResult::from_report(&vault, &report);
    if json {
        print_json(&result);
        return Ok(());
    }
    println!("id: {}", result.id);
    println!("digest: {}", result.digest);
    println!(
        "shadowed: {}{}",
        result.shadowed,
        result
            .live_path
            .as_deref()
            .map_or_default(|path| format!(" ({path})"))
    );
    for line in &result.lines {
        let hash = match line.hash_ok {
            Some(true) => "hash ok",
            Some(false) => "HASH MISMATCH",
            None => "no marker",
        };
        match (&line.at, &line.action) {
            (Some(at), Some(action)) => {
                println!(
                    "  {}:{} delta {} {} ({hash})",
                    line.log, line.line, at, action
                );
            }
            _ => {
                println!("  {}:{} {} ({hash})", line.log, line.line, line.kind);
            }
        }
    }
    println!("linked commits: {}", result.linked_commits.len());
    Ok(())
}

/// `vault archive verify`: the report-only integrity check. Exit 0 =
/// clean; 1 = findings; 2 = error.
fn cmd_vault_archive_verify(log: Option<&Path>, json: bool) -> anyhow::Result<()> {
    let vault = vault_from_cwd()?;
    let report = archive::verify_archives(&vault, log)?;
    let result = ArchiveVerifyResult::from_report(&vault, &report);
    if json {
        print_json(&result);
    } else {
        for stats in &result.logs {
            println!(
                "{}: {} line(s), {} id(s), {} snapshot(s) ({} v2), {} delta(s), \
                 {} invalid, dirty {:.2}",
                stats.path,
                stats.lines,
                stats.ids,
                stats.snapshots,
                stats.v2_snapshots,
                stats.deltas,
                stats.invalid,
                stats.dirty_ratio
            );
        }
        for finding in &result.findings {
            let record = finding
                .id
                .as_deref()
                .map_or_default(|id| format!(" [{id}]"));
            println!(
                "{}:{}: {}{} {}",
                finding.log, finding.line, finding.kind, record, finding.detail
            );
        }
        if !result.duplicate_ids.is_empty() {
            println!("duplicate chains: {}", result.duplicate_ids.join(", "));
        }
        if !result.cross_log_ids.is_empty() {
            println!("cross-log ids: {}", result.cross_log_ids.join(", "));
        }
        if result.findings.is_empty() {
            println!("archive: clean ({} log(s))", result.logs.len());
        }
    }
    if !result.findings.is_empty() {
        std::process::exit(nask::EXIT_NEGATIVE);
    }
    Ok(())
}

/// The shared listing pipeline behind `nask issue list` and
/// `nask issue ready`: the ONE core filter (status ∧ type ∧ labels ∧
/// parent — the type filter validates loudly against the vault's type
/// machine; the parent clause enumerates one parent's live children),
/// the derived readiness filter (`ready`), the shared sort ordering,
/// and the limit truncation. Returns the windowed rows beside the
/// applied page facts: the CLI has no offset, so `offset` is 0 and
/// `limit` is the effective window size (equal to `total` when
/// unbounded).
fn issue_listing(
    vault: &Vault,
    params: &P::IssueListParams,
    label: &[String],
    reverse: bool,
    ready: bool,
) -> anyhow::Result<(Vec<issue::Issue>, PageInfo)> {
    let status_filter = params
        .status
        .as_deref()
        .map(IssueStatus::from_str)
        .transpose()
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let mut issues = issue::list_issues(vault)?;
    let machine = vault.type_machine()?;
    issue::filter_issues(
        &mut issues,
        status_filter,
        params.issue_type.as_deref(),
        label,
        params.parent.as_deref(),
        &machine,
    )
    .map_err(|error| anyhow::anyhow!("{error}"))?;
    if ready {
        // The derived readiness filter: one shared predicate retains
        // the issues with no open blockers.
        let readiness = readiness::gather(vault)?;
        readiness.retain_ready(&mut issues);
    }
    // One sort ordering serves the CLI and the MCP `list` tool's issue
    // and ready arms. The declared enum fields carry the ranks a
    // declared-field sort reads.
    let declared = vault.declared_enum_fields()?;
    issue::sort_issues(&mut issues, &params.sort, reverse, &declared)
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let total = issues.len();
    if params.limit == Some(0) {
        return Err(anyhow::anyhow!("--limit must be at least 1"));
    }
    if let Some(limit) = params.limit {
        issues.truncate(limit);
    }
    let page = PageInfo::new(params.limit.unwrap_or(total), 0, total);
    Ok((issues, page))
}

/// Render an issue listing — the shared presentation of `nask issue
/// list` and `nask issue ready`: the text lines, or the typed
/// `IssueListResult` envelope under `--json`.
fn print_issue_listing(
    vault: &Vault,
    issues: &[issue::Issue],
    page: PageInfo,
    json: bool,
) -> anyhow::Result<()> {
    let machine = vault.type_machine()?;
    let pool = issue::list_issues_with_archive(vault)?;
    let hierarchy = hierarchy::build(&pool);
    if json {
        print_json(&IssueListResult {
            issues: issues
                .iter()
                .map(|issue| issue_summary(issue, &machine, &hierarchy))
                .collect(),
            page,
        });
    } else {
        for issue in issues {
            let rollup = subtask::subtasks(&issue.body).map_or_default(|items| {
                let total = items.len();
                let done = total - subtask::unchecked_count(&items);
                format!(" ({done}/{total} subtasks)")
            });
            let parent = issue
                .parent
                .as_deref()
                .map_or_default(|parent| format!(" (parent: {parent})"));
            let progress =
                hierarchy::rollup_for(&hierarchy, issue, &machine).map_or_default(|rollup| {
                    format!(" ({}/{} children closed)", rollup.closed, rollup.total)
                });
            println!(
                "{} [{}] {} {} - {}{}{}{}",
                issue.id,
                issue.status,
                issue.priority,
                issue.r#type,
                issue.title,
                rollup,
                parent,
                progress
            );
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "clap subcommand dispatch: one match arm per issue operation"
)]
fn cmd_issue(command: IssueCommands) -> anyhow::Result<()> {
    match command {
        IssueCommands::Read {
            id,
            range,
            all,
            json,
        } => {
            // The issue-scoped alias of the unified read surface: the
            // issue id resolves through the same target resolver as the
            // top-level `nask read`, so the
            // numbered read, expect_version token, protected flags, and
            // `--all`/`--range` semantics are identical. `--json`
            // matches the unified `read` tool shape. The alias stays on
            // the numbered surface (`full` mode).
            cmd_unified_read(&UnifiedReadArgs {
                target: &id,
                range: range.as_deref(),
                all,
                mode: "full",
                section: None,
                map_free: false,
                json,
                depth: None,
                edge: None,
                direction: None,
                to: None,
                scope: ReadScope::Issue,
            })
        }
        IssueCommands::Create {
            title,
            body_file,
            template,
            issue_type,
            parent,
            slug,
            project,
            priority,
            label,
            field,
            json,
        } => {
            let vault = vault_from_cwd()?;
            let machine = vault.type_machine()?;
            // The shared template/type resolver: an explicit --type wins;
            // a template named after a declared type infers it;
            // type-adjacent undeclared names are loud.
            let issue_type =
                machine.resolve_issue_type(template.as_deref(), issue_type.as_deref())?;
            let body = match template {
                Some(name) => {
                    // Build the Description from a bundled issue
                    // template (or a user override) rendered with the
                    // title/creation context. A template frontmatter
                    // block is split off and never rendered: issue
                    // frontmatter is tracker-owned; doctor warns on
                    // templates carrying one.
                    let source = template::resolve_issue_template(&vault, &name)?;
                    let now = issue::now_rfc3339();
                    let ctx = template::ctx_for(&title, "", &now);
                    Some(template::render_issue_template(&source, &ctx)?)
                }
                None => read_body(body_file.as_deref())?,
            };
            let fields = parse_field_args(&field)?;
            let issue = issue::create_issue_full_with_fields(
                &vault,
                &title,
                body.as_deref(),
                &issue_type,
                parent.as_deref(),
                slug.as_deref(),
                project.as_deref(),
                priority,
                &label,
                &fields,
            )?;
            if json {
                let issues = issue::list_issues(&vault)?;
                let hierarchy = hierarchy::build(&issues);
                let mut summary = issue_summary(&issue, &machine, &hierarchy);
                // `--json` carries the produced artifact's bounded
                // warnings (the cheap set) instead of the stderr lines
                // the human mode prints.
                if let Ok(path) = issue::find_issue_path(&vault, &issue.id) {
                    summary.set_warnings(file_warnings(&vault, &path));
                }
                print_json(&summary);
            } else {
                println!("{} {}", issue.id, issue.title);
                if let Ok(path) = issue::find_issue_path(&vault, &issue.id) {
                    warn_lint_findings(&vault, &path);
                }
            }
            Ok(())
        }
        IssueCommands::Show { id, json, links } => {
            let vault = vault_from_cwd()?;
            let issue = issue::read_issue(&vault, &id)?;
            // Archived issues have no markdown file; their document is
            // rendered from the JSONL record.
            let path = issue::find_issue_path(&vault, &issue.id).ok();
            if json {
                let machine = vault.type_machine()?;
                let issues = issue::list_issues_with_archive(&vault)?;
                let hierarchy = hierarchy::build(&issues);
                let mut detail = issue_detail(&issue, &machine, &hierarchy);
                // --links is honored in JSON mode too: the dynamic git
                // links ride along as `linked_commits` — the same
                // [`nask_core::git_links::LinkedCommit`] DTO the `read`
                // `view: commits` face serializes — plus the truncation
                // flag.
                if links {
                    match resolve_linked_commits(&vault, &issue.id) {
                        Ok((commits, truncated)) => {
                            warn_truncated_walk(truncated);
                            detail.linked_commits = Some(commits);
                            detail.links_truncated = Some(truncated);
                        }
                        Err(e) => eprintln!("nask: git links: {e}"),
                    }
                }
                print_json(&detail);
            } else {
                match &path {
                    Some(path) => print!("{}", fs::read_to_string(path)?),
                    None => print!("{}", issue::render_issue(&issue)),
                }
                // Subtask rollup, computed at read time (never stored):
                // `2/3 subtasks` after the document when a checklist
                // exists.
                if let Some(items) = subtask::subtasks(&issue.body) {
                    let total = items.len();
                    let done = total - subtask::unchecked_count(&items);
                    println!("{done}/{total} subtasks");
                }
                // Hierarchy, computed at read time: parent,
                // children count, and children progress for
                // done_when_children_done types.
                if let Some(parent) = &issue.parent {
                    println!("parent: {parent}");
                }
                let machine = vault.type_machine()?;
                // Archived closed children still count in rollups.
                let issues = issue::list_issues_with_archive(&vault)?;
                let hierarchy = hierarchy::build(&issues);
                let count = hierarchy.child_count(&issue.id);
                if count > 0 {
                    match hierarchy::rollup_for(&hierarchy, &issue, &machine) {
                        Some(rollup) => println!(
                            "children: {count} ({}/{} closed)",
                            rollup.closed, rollup.total
                        ),
                        None => println!("children: {count}"),
                    }
                }
                // Git-linked commits, resolved dynamically when
                // --links is set.
                if links {
                    cmd_issue_show_links(&vault, &issue.id);
                }
            }
            Ok(())
        }
        IssueCommands::List {
            params,
            label,
            reverse,
            json,
        } => {
            let vault = vault_from_cwd()?;
            let (issues, page) = issue_listing(&vault, &params, &label, reverse, false)?;
            print_issue_listing(&vault, &issues, page, json)
        }
        IssueCommands::Ready {
            params,
            label,
            reverse,
            json,
        } => {
            let vault = vault_from_cwd()?;
            let (issues, page) = issue_listing(&vault, &params, &label, reverse, true)?;
            print_issue_listing(&vault, &issues, page, json)
        }
        IssueCommands::Query {
            limit,
            json,
            explain,
            query,
        } => cmd_query(&QueryParams {
            scope: SearchScope::Issues,
            limit,
            quiet: false,
            json,
            explain,
            query: &query,
        }),
        IssueCommands::Edit { id } => {
            let vault = vault_from_cwd()?;
            cmd_issue_edit(&vault, &id)
        }
        IssueCommands::Subtask { command } => cmd_issue_subtask(command),
        IssueCommands::Comment { command } => cmd_issue_comment(command),
        IssueCommands::Delete { id, expect_version } => {
            let expect_version = read_expect_version(&expect_version)?;
            let vault = vault_from_cwd()?;
            // The delete carries a mandatory expect_version token for
            // the current bytes; a stale token is a loud rejection.
            let target = issue::delete_issue_checked(&vault, &id, &expect_version)?;
            println!(
                "{} -> {}",
                id,
                nask_core::graph::vault_relative_path(&vault, &target)
            );
            Ok(())
        }
        IssueCommands::Archive {
            ids,
            closed_only,
            dry_run,
            json,
        } => cmd_issue_archive(&ids, closed_only, dry_run, json),
        IssueCommands::Related { command } => cmd_issue_related(command),
        IssueCommands::Supersedes { command } => cmd_issue_supersedes(command),
        IssueCommands::Deps { command } => cmd_issue_deps(command),
        IssueCommands::Links { params, json } => {
            let P::IssueRefParams { id } = params;
            let vault = vault_from_cwd()?;
            cmd_issue_links(&vault, &id, json)
        }
        IssueCommands::Update {
            id,
            expect_version,
            title,
            status,
            body_file,
            allow_replace,
            priority,
            label,
            remove_label,
            close,
            reopen,
            force,
            issue_type,
            parent,
            field,
        } => {
            // `--expect-version -` reads the token from stdin.
            let expect_version = read_expect_version(&expect_version)?;
            let vault = vault_from_cwd()?;
            let machine = vault.type_machine()?;
            let fallback_machine: StatusMachine = vault.status_machine()?;
            let mut issue = issue::read_issue(&vault, &id)?;
            // Validate the caller-supplied expect_version before any
            // read-modify-write so a stale token surfaces loudly. The
            // checked writer re-validates under the per-issue lock below.
            issue::validate_issue_version_on_disk(&vault, &issue, &expect_version)
                .map_err(|error| anyhow::anyhow!(error))?;
            let now = issue::now_rfc3339();
            // The read-back: an opted-in whole-container body write
            // names what it replaced, so capture the pre-write body.
            let pre_body = issue.body.clone();
            if reopen {
                issue.reopen(&now)?;
            }
            // The body-file replaces the full `## Description` section
            // (same `set_body` seam as the MCP `issue_update`
            // body arg — identical semantics on both transports); the
            // whole-container write is refused without --allow-replace.
            if let Some(body) = read_body(body_file.as_deref())? {
                issue.set_body(&body, &now, allow_replace)?;
            }
            if let Some(new_type) = issue_type {
                // Changing to a leaf type while children exist is rejected
                // (leaf types are child-only); the child count
                // is computed from the on-disk tree at mutation time
                // (archived closed children count too).
                let issues = issue::list_issues_with_archive(&vault)?;
                let child_count = hierarchy::build(&issues).child_count(&issue.id);
                issue.set_type_checked(&new_type, &now, &machine, child_count)?;
            }
            // Hierarchy reparenting after create — the validations
            // mirror `issue create --parent` (exists, not a
            // leaf type) plus self-parent and cycle safety; `--parent ""`
            // clears the edge.
            if let Some(parent) = parent {
                issue::set_parent_checked(&vault, &mut issue, Some(&parent), &now)?;
            }
            // Status transitions are validated against the issue's type
            // machine; an issue whose type is not in the vault's `types:`
            // map falls back to the vault's flat default machine.
            let status_machine: &StatusMachine = match machine.machine_for(&issue.r#type) {
                Ok(config) => config.status_machine(),
                Err(_) => &fallback_machine,
            };
            // The dependency close guard is the ONE seam every explicit
            // close runs through (`deps.close_gating`): a status write
            // (`close_guard::set_status`, which guards a write that lands
            // on `closed`) and the `--close` arm below both evaluate it
            // before any mutation, and its report-mode warning prints
            // after the write below.
            let mut close_warning = None;
            if let Some(status) = status {
                let parsed = status.parse::<IssueStatus>()?;
                close_warning = nask_core::close_guard::set_status(
                    &vault,
                    &mut issue,
                    parsed,
                    &now,
                    status_machine,
                    force,
                )?;
            }
            if let Some(priority) = priority {
                issue.set_priority(priority, &now);
            }
            // The same normalization birth state applies — trim, reject
            // empties loudly, dedupe — so a label written via update is
            // reachable via `tags:<label>` search.
            let labels = issue::normalize_labels(&label)?;
            for label in &labels {
                issue.add_label(label, &now)?;
            }
            for label in &remove_label {
                issue.remove_label(label, &now)?;
            }
            // The guarded close seam: evaluates the dependency guard
            // first, then runs the close.
            if let Some(reason) = close {
                close_warning = nask_core::close_guard::close_issue(
                    &vault,
                    &mut issue,
                    &reason,
                    &now,
                    status_machine,
                    force,
                )?;
                // Static capture (locked hybrid): populate
                // `linked_commits` from the dynamic query BEFORE the
                // write, so the archived record carries the commits.
                capture_linked_commits_on_close(&vault, &mut issue);
            }
            // `--field KEY=VALUE`: reserved keys are
            // rejected, declared field_types are checked, and every
            // declared mandatory field must be present after the
            // update — nothing is written when the enforcement fails.
            let fields = parse_field_args(&field)?;
            issue::apply_issue_fields(&vault, &mut issue.extra, &fields)?;
            // The canonical writer moves the file to its status subdir when
            // the status changed (state visible in `git status`); the
            // checked variant re-validates the caller-supplied expect_version
            // under the per-issue lock so a concurrent writer that lands
            // between the outer preflight and the inner write surfaces as
            // a stale-expect_version error instead of a lost update.
            //
            // The retitle runs at the write site so its slug scan sees the
            // directory the file lands in (a same-call status move included)
            // and the write sits inside the retitle's critical section; a
            // move without a retitle runs the placement entry, which settles
            // the destination slug directory's namespace under its lock.
            match title.as_deref() {
                Some(title) => {
                    issue::retitle_issue_checked(&vault, &mut issue, title, &now, &expect_version)?;
                }
                None => {
                    issue::write_issue_placed_checked(&vault, &mut issue, &expect_version)?;
                }
            }
            println!("{} {}", issue.id, issue.title);
            // Print the token of the persisted state (a close compacts
            // to the archive — the record is re-read, never the pre-write
            // memory).
            println!("version: {}", issue::read_issue(&vault, &id)?.version());
            // The close guard's report-mode warning heads the warnings
            // (the closed issue's file is compacted, so the cheap set
            // below has nothing to read).
            if let Some(warning) = &close_warning {
                print_warning(warning);
            }
            // Warnings: the opted-in body write's replacement notice
            // heads the list, then the produced artifact's cheap set
            // (stderr — the human-mode channel).
            if let Ok(path) = issue::find_issue_path(&vault, &id) {
                let display = nask_core::graph::vault_relative_path(&vault, &path);
                if let Some(warning) =
                    nask_core::warning::body_replace_warning(&display, &pre_body, &issue.body)
                {
                    print_warning(&warning);
                }
                warn_lint_findings(&vault, &path);
            }
            Ok(())
        }
    }
}

/// `issue comment add|list`: the threaded, append-only `## Comments`
/// section after `## History` — the mirror of `doc comment add|list`
/// (same id scheme `c1…` / replies `c1-r1…` one level deep, same
/// author chain `NASK_ACTOR` → vault `author:` → git identity, never the
/// OS user). `add` records `comment added: <id>` in the history and the
/// issue is written through the canonical path.
fn cmd_issue_comment(command: IssueCommentCommands) -> anyhow::Result<()> {
    match command {
        IssueCommentCommands::Add { params } => {
            let P::IssueCommentAddParams {
                id,
                expect_version,
                body,
                reply_to,
            } = params;
            let vault = vault_from_cwd()?;
            let body = read_codeblock_content(&body)?;
            // The mutation verb desugars into the typed `comment_add`
            // element op through THE shared core seam (the issue pipeline
            // threads it via `Issue::add_comment`, live or archived); the
            // porcelain output stays byte-stable.
            let op = ElementOp::CommentAdd(CommentAddOp { body, reply_to });
            let outcome =
                element_edit(&vault, &id, expect_version.as_deref().unwrap_or(""), &[op])?;
            for line in &outcome.result.elements[0].details {
                println!("{line}");
            }
            // The token of the persisted state after the write.
            println!("version: {}", outcome.result.version);
            // Live issues lint their markdown; archived issues mutate a
            // JSONL record and skip the lint pass (retired behavior).
            if outcome.result.changed && outcome.path.extension().is_some_and(|ext| ext == "md") {
                warn_lint_findings(&vault, &outcome.path);
            }
            Ok(())
        }
        IssueCommentCommands::List { params } => {
            let P::IssueCommentListParams { id, limit, offset } = params;
            let vault = vault_from_cwd()?;
            // The same ONE comments seam as `doc comment list`: one
            // window contract, one index-only shape across transports.
            let result = nask_core::unified::comments(
                &vault,
                &id,
                nask_core::unified::CommentOp::List,
                None,
                None,
                None,
                None,
                limit,
                offset,
            )?;
            print_comment_index(&result);
            Ok(())
        }
        IssueCommentCommands::Show { params } => {
            let P::IssueCommentShowParams { id, comment_id } = params;
            cmd_comment_show(&id, &comment_id, CommentFamily::Issue)
        }
    }
}

/// `issue subtask list|set`: manage the `## Subtasks` checklist.
///
/// `set` defaults to `--done` when neither flag is given; `--done` and
/// `--undone` together are rejected by clap. Setting an item that already
/// carries the requested state is a no-op (no history entry). The first
/// `set` on an issue without a section creates it.
fn cmd_issue_subtask(command: SubtaskCommands) -> anyhow::Result<()> {
    match command {
        SubtaskCommands::List { params } => {
            let P::IssueRefParams { id } = params;
            let vault = vault_from_cwd()?;
            let issue = issue::read_issue(&vault, &id)?;
            match subtask::subtasks(&issue.body) {
                Some(items) => {
                    for item in &items {
                        let state = if item.done { "[x]" } else { "[ ]" };
                        println!("{} {state} {}", item.index, item.text);
                    }
                }
                None => println!(
                    "{}: no subtasks (issue has no ## Subtasks section)",
                    issue.id
                ),
            }
            Ok(())
        }
        SubtaskCommands::Set {
            id,
            expect_version,
            index,
            done,
            undone,
            reason,
        } => {
            let vault = vault_from_cwd()?;
            // `--expect-version -` reads the token from stdin.
            let expect_version = read_expect_version(&expect_version)?;
            let actor = author::resolve(&vault)?;
            let now = issue::now_rfc3339();
            // Archived (compacted) issues are mutated by direct JSON
            // edit of the archive record — no markdown round-trip:
            // archive_subtask_set flips the checkbox marker inside the
            // record's body field, refreshes the structured subtask
            // state to match, and appends the corrected
            // record with a fresh canonical-line hash. Live issues go
            // through markdown.
            let archived = issue::find_issue_path(&vault, &id).is_err();
            let change = if archived {
                // Preflight the caller-supplied expect_version before
                // the direct-JSON archive mutation (the archive path has
                // no expect_version-token seam of its own — the same
                // contract as `issue comment add`). A stale token never
                // appends a corrected record.
                let issue = issue::read_issue(&vault, &id)?;
                issue::validate_issue_version_on_disk(&vault, &issue, &expect_version)
                    .map_err(|error| anyhow::anyhow!(error))?;
                archive::archive_subtask_set(
                    &vault,
                    &id,
                    index,
                    done || !undone,
                    reason.as_deref(),
                    &now,
                    Some(&actor),
                )?
            } else {
                // Preflight the caller-supplied expect_version before
                // any mutation. The checked writer re-validates under
                // the per-issue lock below.
                let mut issue = issue::read_issue(&vault, &id)?;
                issue::validate_issue_version_on_disk(&vault, &issue, &expect_version)
                    .map_err(|error| anyhow::anyhow!(error))?;
                let change = subtask::set_subtask(
                    &mut issue,
                    index,
                    done || !undone,
                    reason.as_deref(),
                    &now,
                    Some(&actor),
                )?;
                // A no-op state (the item already carries it) touches
                // nothing — no file write.
                if change.changed {
                    issue::write_issue_checked(&vault, &issue, &expect_version)?;
                }
                change
            };
            // A no-op state (the item already carries it) touches
            // nothing — no record append, no file write.
            let verb = if change.item.done { "done" } else { "undone" };
            let noop = if change.changed { "" } else { "already " };
            let created = if change.created {
                " (created ## Subtasks section)"
            } else {
                ""
            };
            println!(
                "{} subtask {} {}{}: {:?}{}",
                id, change.item.index, noop, verb, change.item.text, created
            );
            // The token of the persisted state after the write (a no-op
            // still returns the current token).
            println!("version: {}", issue::read_issue(&vault, &id)?.version());
            Ok(())
        }
    }
}

/// `issue edit`: open the issue in `$EDITOR`, then repair the edited file
/// to the canonical render when it changed. The repair re-parses the file,
/// rewrites it as the canonical serialization — so a hand-mangled file is
/// normalized, and the obsolete `content_hash`/`word_count` keys (written
/// by earlier nask versions) strip as a consequence of the render — bumps
/// `updated_at`, and appends the paired `## History` entry, both stamped
/// from ONE shared timestamp (the pairing `nask vault doctor` asserts).
/// The user's own edits are preserved as content. A no-op edit (unchanged
/// file) touches nothing.
///
/// Archived (compacted) issues are materialized first (hybrid
/// hydration): the record is written to `issues/<status>/<id>.md` —
/// `closed/` for archived closed issues, preserving the status — and the
/// editor runs on that file. The materialized file stays even when the
/// edit is a no-op: an edited issue is by definition active again.
fn cmd_issue_edit(vault: &Vault, id: &str) -> anyhow::Result<()> {
    let issue = issue::read_issue(vault, id)?;
    let path = match issue::find_issue_path(vault, &issue.id) {
        Ok(path) => path,
        // Archived: no markdown file exists — hydrate it first. Markdown
        // then shadows the archive record on reads (markdown wins).
        Err(_) => issue::materialize_issue(vault, &issue)?,
    };
    if edit_file(vault, &path)? {
        // The post-editor repair runs in core under the per-issue
        // cross-process lock and the shared atomic writer — a direct
        // unlocked `fs::write` would open a lost-update window against
        // concurrent MCP mutations.
        issue::repair_after_editor_edit(vault, &issue.id, &path)?;
        // Warn-only lint surfacing: findings on stderr, save
        // never blocked.
        warn_lint_findings(vault, &path);
        println!("{}", nask_core::graph::vault_relative_path(vault, &path));
    } else {
        println!(
            "{}: unchanged",
            nask_core::graph::vault_relative_path(vault, &path)
        );
    }
    Ok(())
}

/// Run `$EDITOR` on `path`. Returns `true` when the file changed.
///
/// `EDITOR` is split on shell-like whitespace, so `EDITOR="code --wait"`
/// and wrapper scripts with flags work; quoted arguments are not parsed
/// (use a script wrapper when a path contains spaces). An unset or empty
/// `EDITOR` is a hard error, and a failing editor exits the command with
/// the editor's status.
///
/// Known non-blocking editors auto-wait: when the binary is `code`,
/// `code-insiders`, or `codium` and no `--wait`/`-w` is present, `--wait`
/// is appended — without it the CLI returns at spawn and the file is read
/// before the user finishes editing.
///
/// # Errors
///
/// When `EDITOR` is unset/empty, cannot be spawned, exits non-zero, or the
/// file disappears while the editor runs.
fn edit_file(vault: &Vault, path: &Path) -> anyhow::Result<bool> {
    let editor = std::env::var("EDITOR").map_err(|_| {
        anyhow::anyhow!("EDITOR is not set — set EDITOR to your editor before editing")
    })?;
    if editor.trim().is_empty() {
        return Err(anyhow::anyhow!("EDITOR is set but empty"));
    }
    // Shell-like whitespace splitting: program + args. Quoted arguments
    // are not supported — a script wrapper is the documented escape hatch.
    let mut words = editor.split_whitespace();
    let program = words
        .next()
        .ok_or_else(|| anyhow::anyhow!("EDITOR is set but empty"))?;
    let mut args: Vec<&str> = words.collect();
    // VS Code-family CLIs return at spawn unless --wait is given. Append
    // it unless the user already asked for it.
    let basename = Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if matches!(basename, "code" | "code-insiders" | "codium")
        && !args.iter().any(|arg| *arg == "--wait" || *arg == "-w")
    {
        args.push("--wait");
    }
    let before = fs::read(path).map_err(|error| {
        anyhow::anyhow!(
            "{}: io error: {error}",
            nask_core::graph::vault_relative_path(vault, path)
        )
    })?;
    let status = std::process::Command::new(program)
        .args(&args)
        .arg(path)
        .status()
        .map_err(|error| anyhow::anyhow!("cannot run editor {editor:?}: {error}"))?;
    if !status.success() {
        return Err(anyhow::anyhow!("editor {editor:?} exited with {status}"));
    }
    let after = fs::read(path).map_err(|error| {
        anyhow::anyhow!(
            "{}: cannot read after edit: {error}",
            nask_core::graph::vault_relative_path(vault, path)
        )
    })?;
    Ok(after != before)
}

/// Read the expect-version token: a `-` value reads one line (stripped)
/// from stdin (pipelines never pass secrets through argv);
/// anything else passes through verbatim.
fn read_expect_version(value: &str) -> anyhow::Result<String> {
    if value != "-" {
        return Ok(value.to_string());
    }
    let mut buffer = String::new();
    std::io::stdin().read_line(&mut buffer)?;
    Ok(buffer.trim_end_matches(['\n', '\r']).to_string())
}

fn read_body(body_file: Option<&str>) -> anyhow::Result<Option<String>> {
    match body_file {
        None => Ok(None),
        Some("-") => {
            let mut buffer = String::new();
            std::io::stdin().read_to_string(&mut buffer)?;
            Ok(Some(buffer))
        }
        Some(path) => Ok(Some(read_body_file(path)?)),
    }
}

/// Read a body file, naming the file in errors so a typo is diagnosable.
fn read_body_file(path: &str) -> anyhow::Result<String> {
    fs::read_to_string(path)
        .map_err(|error| anyhow::anyhow!("cannot read body file {path:?}: {error}"))
}

/// Resolve a content carrier: `-` reads stdin, `@path` reads the named
/// file, and anything else is the payload itself. Every edit branch
/// resolves its payload here, so the carriers mean the same thing on the
/// coordinate splices, the JSON batch, and `search_replace`.
fn resolve_content_carrier(value: &str) -> anyhow::Result<String> {
    if value == "-" {
        let mut buffer = String::new();
        std::io::stdin().read_to_string(&mut buffer)?;
        return Ok(buffer);
    }
    if let Some(path) = value.strip_prefix('@') {
        return read_body_file(path);
    }
    Ok(value.to_string())
}

/// Parse repeatable `--field KEY=VALUE` args (house style — Heroku
/// RFC 000282): the FIRST `=` splits key and value, so a
/// value containing `=` (e.g. `note=a=b`) keeps the rest verbatim. A
/// missing `=` is a loud usage error. Values parse with YAML scalar
/// semantics (`parse_frontmatter_value`): `sprint=12` is an int,
/// `owner=alice` a string — the same semantics as `doc frontmatter set`.
///
/// # Errors
///
/// When an argument has no `=` or an empty key (expected `KEY=VALUE`),
/// or its value does not parse as YAML.
fn parse_field_args(fields: &[String]) -> anyhow::Result<Vec<(String, serde_yaml::Value)>> {
    let mut out = Vec::with_capacity(fields.len());
    for arg in fields {
        let Some((key, value)) = arg.split_once('=') else {
            bail!("invalid --field argument {arg:?}: expected KEY=VALUE");
        };
        if key.is_empty() {
            bail!("invalid --field argument {arg:?}: empty key (expected KEY=VALUE)");
        }
        let value = parse::parse_frontmatter_value(value, false)
            .map_err(|error| anyhow::anyhow!("invalid --field value for {key:?}: {error}"))?;
        out.push((key.to_string(), value));
    }
    Ok(out)
}

/// Build [`ToolAnnotation`]s for the CLI from the shared gating table
/// ([`nask_api::TOOL_ANNOTATIONS`]): every router tool plus the
/// `CLI_ONLY` destructive synthetics — the identical set the MCP server
/// gates with. The table is proven equal to the live registry by the
/// drift gate (`nask-mcp` `surface_snapshots.rs`).
fn tool_annotations_for_cli() -> Vec<ToolAnnotation> {
    nask_api::TOOL_ANNOTATIONS
        .iter()
        .map(|(name, destructive)| ToolAnnotation {
            name: (*name).to_string(),
            destructive: *destructive,
        })
        .collect()
}

/// `nask mcp`: run the MCP server.
///
/// stdio (default) serves the newline-delimited JSON-RPC frames on
/// stdout with logs on stderr; HTTP mode (`--http`) passes the resolved
/// bind/port and allowlist values to the server, which validates them —
/// a non-loopback bind without an explicit allowlist is refused before
/// the socket opens.
fn cmd_mcp(
    http: bool,
    bind: std::net::IpAddr,
    port: u16,
    allowed_hosts: &[String],
    allowed_origins: &[String],
) -> anyhow::Result<()> {
    if http {
        nask_mcp::http::serve_http_blocking(&nask_mcp::http::HttpOptions {
            bind,
            port,
            allowed_hosts: allowed_hosts.to_vec(),
            allowed_origins: allowed_origins.to_vec(),
        })
        .context("serve MCP over HTTP")
    } else {
        nask_mcp::run_stdio().context("serve MCP over stdio")
    }
}

/// Display git-linked commits for an issue (dynamic pull via gix).
fn cmd_issue_show_links(vault: &Vault, id: &str) {
    match resolve_linked_commits(vault, id) {
        Ok((commits, truncated)) if commits.is_empty() => {
            warn_truncated_walk(truncated);
            println!("Linked commits: (none)");
        }
        Ok((commits, truncated)) => {
            warn_truncated_walk(truncated);
            println!("Linked commits (dynamic):");
            for c in &commits {
                println!("  {} {} ({})", c.short_sha(), c.subject, c.date);
            }
        }
        Err(e) => {
            eprintln!("nask: git links: {e}");
        }
    }
}

/// List git-linked commits for an issue, optionally as JSON.
#[expect(
    clippy::unnecessary_wraps,
    reason = "handler signature stays uniform with the other fallible command handlers"
)]
fn cmd_issue_links(vault: &Vault, id: &str, json: bool) -> anyhow::Result<()> {
    let (commits, truncated) = match resolve_linked_commits(vault, id) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("nask: git links: {e}");
            std::process::exit(nask::EXIT_ERROR);
        }
    };
    warn_truncated_walk(truncated);

    if json {
        // The shared [`IssueLinksResult`] DTO — the exact shape the
        // `read` tool's `commits` view returns as structuredContent (id
        // + commits + truncation flag).
        print_json(&IssueLinksResult {
            id: id.to_string(),
            commits,
            truncated,
        });
    } else if commits.is_empty() {
        println!("(no linked commits)");
    } else {
        for c in &commits {
            println!("{} {} ({})", c.short_sha(), c.subject, c.date);
        }
    }
    Ok(())
}

/// Surface the `max_commits` truncation on stderr — a truncated walk
/// must never pass silently (the results may be incomplete).
fn warn_truncated_walk(truncated: bool) {
    if truncated {
        eprintln!(
            "nask: git links: commit walk truncated at git_links.max_commits — \
             results may be incomplete; raise git_links.max_commits for a full list"
        );
    }
}

/// Resolve linked commits for an issue id: loads the `git_links:`
/// config from `nask.yaml` (custom prefixes take effect), opens the
/// git repo via gix, and queries the dynamic walk. Returns the
/// commits (newest first) and the walk's truncation flag.
fn resolve_linked_commits(
    vault: &Vault,
    id: &str,
) -> anyhow::Result<(Vec<nask_core::git_links::LinkedCommit>, bool)> {
    Ok(nask_core::git_links::capture_linked_commits(vault, id)?)
}

/// Static capture for the locked hybrid: when an issue closes, the
/// dynamic query runs BEFORE the write and its commits are stored in
/// the `linked_commits` frontmatter field, so the archived record
/// carries them (archive portability) and hydrated shows render them.
/// Best-effort: a missing or empty git repo never blocks a close
/// (nothing to capture), but a malformed `git_links:` config warns —
/// config typos must not pass silently.
fn capture_linked_commits_on_close(vault: &Vault, issue: &mut nask_core::issue::Issue) {
    use nask_core::git_links::GitLinksError;
    match nask_core::git_links::capture_linked_commits(vault, &issue.id) {
        Ok((commits, truncated)) => {
            warn_truncated_walk(truncated);
            if !commits.is_empty() {
                issue.linked_commits = Some(commits);
            }
        }
        // No git repo / empty repo: nothing to capture — silent.
        Err(
            GitLinksError::Git(_) | GitLinksError::NoHead | GitLinksError::NotARepository { .. },
        ) => {}
        // Config bugs are user-visible and never silently swallowed.
        Err(e) => eprintln!("nask: git links: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{is_broken_pipe_message, parse_section_path};

    #[test]
    fn std_print_epipe_payload_matches() {
        // std's print!/println! panic payload when the consumer closed
        // the pipe early (`doc show <big> | head`).
        assert!(is_broken_pipe_message(
            "failed printing to stdout: Broken pipe (os error 32)"
        ));
    }

    #[test]
    fn clap_complete_epipe_payload_matches() {
        // clap_complete's internal write panic (`completion zsh | head`).
        assert!(is_broken_pipe_message(
            "failed to write completion file: Os { code: 32, kind: BrokenPipe, message: \"Broken pipe\" }"
        ));
    }

    #[test]
    fn non_epipe_stdout_failure_does_not_match() {
        // A stdout write failure that is NOT a broken pipe (ENOSPC/EIO)
        // must keep the default panic hook — a loud panic with
        // diagnostics, never a silent 141.
        assert!(!is_broken_pipe_message(
            "failed printing to stdout: No space left on device (os error 28)"
        ));
        assert!(!is_broken_pipe_message(
            "failed printing to stdout: Input/output error (os error 5)"
        ));
    }

    #[test]
    fn unrelated_panic_does_not_match() {
        assert!(!is_broken_pipe_message("index out of bounds"));
        assert!(!is_broken_pipe_message(""));
    }

    #[test]
    fn section_path_splits_on_single_slashes() {
        // The plain spelling stays the segment separator.
        assert_eq!(parse_section_path("Design/Details"), ["Design", "Details"]);
        assert_eq!(parse_section_path("A/B/C"), ["A", "B", "C"]);
    }

    #[test]
    fn section_path_doubled_slash_escapes_a_literal_slash() {
        // A heading titled `Design/Details` is one segment; the doubled
        // slash spells its literal slash (the unescaped form is the
        // two-segment selector).
        assert_eq!(parse_section_path("Design//Details"), ["Design/Details"]);
        assert_eq!(parse_section_path("A//B//C"), ["A/B/C"]);
        assert_eq!(
            parse_section_path("Intro/Over view//continued"),
            ["Intro", "Over view/continued"]
        );
        // n consecutive slashes spell n/2 literals inside ONE segment.
        assert_eq!(parse_section_path("A////B"), ["A//B"]);
        // A doubled slash can also END a segment (a title ending in `/`).
        assert_eq!(parse_section_path("Design//"), ["Design/"]);
    }

    #[test]
    fn section_path_degenerate_forms_match_the_old_split() {
        // Empty, empty segments, and no slashes keep the shapes the bare
        // split produced (no silent behavior change for the spellings
        // that already worked).
        assert_eq!(parse_section_path(""), [""]);
        assert_eq!(parse_section_path("/"), ["", ""]);
        assert_eq!(parse_section_path("/A/"), ["", "A", ""]);
        assert_eq!(parse_section_path("Design"), ["Design"]);
    }
}
