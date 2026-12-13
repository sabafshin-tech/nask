// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! The placement-value parity gate.
//!
//! The `doc_types.<name>.dir` value rule has two renderings: the runtime
//! predicate (`nask_core::config::is_portable_placement_dir`) and the
//! emitted JSON Schema pattern. JSON Schema consumers evaluate patterns in
//! ECMA-262, so Node is the gate; the `jsonschema` crate test is an extra.
//! The shared table lives in [`nask_core::test_support`], and this task
//! evaluates it twice: the runtime rows in Rust, the schema rows through
//! `new RegExp`.
//!
//! A missing `node` fails the task loudly: a gate that skips is not a
//! gate.

use std::process::{Command, ExitCode};

use nask_core::test_support::PLACEMENT_VALUE_CASES;

const NODE_SCRIPT: &str = r#"
const pattern = process.argv[1];
const cases = JSON.parse(process.argv[2]);
const re = new RegExp(pattern);
const failures = [];
if (cases.length === 0) failures.push("the case table is empty");
for (const c of cases) {
  const got = re.test(c.value);
  if (got !== c.schema_accepts) {
    failures.push(`${JSON.stringify(c.value)}: schema ${got ? "accepts" : "refuses"}, table expects ${c.schema_accepts ? "accept" : "refuse"} (runtime ${c.runtime_accepts ? "accept" : "refuse"})`);
  }
  if (!c.schema_accepts && c.runtime_accepts) {
    failures.push(`${JSON.stringify(c.value)}: the schema refuses a value the runtime accepts (the schema must be a superset)`);
  }
}
if (failures.length > 0) {
  console.error(failures.join("\n"));
  process.exit(1);
}
console.log(`placement parity: ${cases.length} cases agree with ECMA-262`);
"#;

/// Run the parity gate: the runtime rows here, the schema rows in Node.
pub fn run() -> ExitCode {
    let mut failures = Vec::new();
    for case in PLACEMENT_VALUE_CASES {
        let got = nask_core::config::is_portable_placement_dir(case.value);
        if got != case.runtime_accepts {
            failures.push(format!(
                "{:?}: runtime {} the value, the table expects {}",
                case.value,
                if got { "accepts" } else { "refuses" },
                if case.runtime_accepts {
                    "accept"
                } else {
                    "refuse"
                }
            ));
        }
        if !case.schema_accepts && case.runtime_accepts {
            failures.push(format!(
                "{:?}: the schema refuses a value the runtime accepts",
                case.value
            ));
        }
    }
    if failures.is_empty() {
        let schema = nask_core::editor::nask_yaml_json_schema();
        let pattern = schema["definitions"]["doc-type-manifest"]["properties"]["dir"]["pattern"]
            .as_str()
            .unwrap_or_default();
        if pattern.is_empty() {
            eprintln!("placement: the emitted schema carries no `dir` pattern");
            return ExitCode::FAILURE;
        }
        let cases: Vec<serde_json::Value> = PLACEMENT_VALUE_CASES
            .iter()
            .map(|case| {
                serde_json::json!({
                    "value": case.value,
                    "runtime_accepts": case.runtime_accepts,
                    "schema_accepts": case.schema_accepts,
                })
            })
            .collect();
        let Ok(cases) = serde_json::to_string(&cases) else {
            eprintln!("placement: the case table does not serialize");
            return ExitCode::FAILURE;
        };
        match Command::new("node")
            .arg("-e")
            .arg(NODE_SCRIPT)
            .arg(pattern)
            .arg(cases)
            .status()
        {
            Ok(status) if status.success() => {}
            Ok(_) => failures.push("the ECMA-262 evaluation disagreed with the table".to_string()),
            Err(error) => {
                eprintln!(
                    "placement: `node` is required for the ECMA-262 gate and could not run: {error}"
                );
                return ExitCode::FAILURE;
            }
        }
    }
    for failure in &failures {
        eprintln!("placement: {failure}");
    }
    if failures.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
