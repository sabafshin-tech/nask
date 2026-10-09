# Surface-eval unified surface fold — findings digest

Advisory signals (measured vs expected; deviations are findings to investigate, never triggers):

| signal | measured | expected (advisory) |
| --- | --- | --- |
| bill_bytes | 77549 B | Δ +4652 B (+6.38%) vs pre-fold baseline 72897 B; corpus ref 161547 B (secondary); final band 71835-145393 B (re-set over the corpus-ratio band) |
| tokens_est | ~19388 (chars/4 approx) | advisory ±20%; bytes authoritative |
| SDR_core | 1.000 | 1.000 floor — no core case loses UNIQUE |
| AR_all | 0.000 | program aim ≤ 0.100, non-increasing |
| MGR_all | 0.000 | ↓ toward 0.0 as folds land |
| misselects | 0 | 0 — unique-winner-must-be-expect |
| P_flag | 2 | corpus pre ≈ 53, predicted post ≈ 11 |
| meanC | 0.4907 | non-increasing across stages, except the recorded structural floor: the uniform `full_payload` property is identical on every schema |

Top confusable pairs (dsim ≥ 0.25 ∧ nsim ≥ 0.5; showing up to 10 of 2):

- issue_create ↔ issue_update — dsim 0.299, nsim 0.500, ssim 0.727
- config ↔ config_set — dsim 0.253, nsim 1.000, ssim 0.500

Per-family SDR (core UNIQUE / core):

- block_elements: 7/7 = 1.000 (8 cases incl. probes)
- config: 2/2 = 1.000 (2 cases incl. probes)
- frontmatter: 3/3 = 1.000 (3 cases incl. probes)
- health: 0/0 = 0.000 (1 cases incl. probes)
- issues: 5/5 = 1.000 (5 cases incl. probes)
- lifecycle: 5/5 = 1.000 (7 cases incl. probes)
- line_surgery: 4/4 = 1.000 (4 cases incl. probes)
- links: 2/2 = 1.000 (6 cases incl. probes)
- query_search_vault: 2/2 = 1.000 (5 cases incl. probes)
- relations: 2/2 = 1.000 (3 cases incl. probes)

Probe states kept as fold evidence: read-section-view [UNIQUE], unified-edit [UNIQUE], toc-compute [UNIQUE], link-list-trio [UNIQUE], link-graph-view [UNIQUE], issue-commits-view [UNIQUE], link-add-external [UNIQUE], related-add [UNIQUE], query-doc-boundary [UNIQUE], query-issue-boundary [UNIQUE], vault-overview [UNIQUE], doctor-fix-repair [UNIQUE]

Paste-ready: attach `baseline/findings.md` to the change note.
