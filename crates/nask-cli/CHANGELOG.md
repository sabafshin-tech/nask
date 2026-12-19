
## [0.1.0-beta.3] - 2026-12-19

### Highlights

Reference identity, managed Markdown, placement and archive growth are explicit.

- **Breaking:** References use explicit path, issue ID, document ID, then unique stem. `doc read` and `issue read` stay family-scoped; document IDs require `PREFIX-xxxxxx`; ambiguity names candidates. Doctor re-mints non-contract IDs and document–issue collisions.
- **Breaking:** Archive eviction and retention are retired. Four config keys now fail to load; `nask vault doctor fix --only archive` removes them. Closed logs seal whole records in 5 MiB segments by default; no issue record is evicted.
- `managed_paths:` types registered Markdown in place. Reads, lists, imports, renames, validation and lint remain served; body edits remain allowed, while frontmatter, delete/restore, comment and default-formatting writes are refused.
- Per-type directories govern create, import and rename placement. `PLACEMENT` warns; doctor `layout` repairs docs-tree documents only.
- **Breaking:** The default `readme` requires seven H2 sections, and plain-Markdown body edits cannot create or remove leading frontmatter.

### Bug Fixes


- *(core)* Hold a move transaction's issue keys across the inbound batch ([#79](https://github.com/sabafshin-tech/nask/pull/79))
- *(core)* Tolerate unreadable content entries in the id scan and report unaddressed issue ids ([#89](https://github.com/sabafshin-tech/nask/pull/89))
- *(core)* Refuse a body edit that changes the frontmatter shape ([#92](https://github.com/sabafshin-tech/nask/pull/92))
- *(core)* Hold the per-issue key around the repair mover and canonicalise delete/restore ([#107](https://github.com/sabafshin-tech/nask/pull/107))
- *(core)* Hold and revalidate a move's inbound source ([#113](https://github.com/sabafshin-tech/nask/pull/113))
- *(core)* Settle an issue write's stem and compact the written target ([#114](https://github.com/sabafshin-tech/nask/pull/114))
- *(core)* Correct residual guide claims in product strings and tests ([#142](https://github.com/sabafshin-tech/nask/pull/142))
- *(nask)* Report and repair non-contract document ids ([#88](https://github.com/sabafshin-tech/nask/pull/88))
- *(cli)* Resolve the search_replace content carriers ([#93](https://github.com/sabafshin-tech/nask/pull/93))
- *(core)* Harden doc rename and move reporting ([#104](https://github.com/sabafshin-tech/nask/pull/104))
- *(core)* Re-anchor a moved document's own forward links ([#105](https://github.com/sabafshin-tech/nask/pull/105))
- *(core)* Harden the doctor repairs' move and index contracts ([#106](https://github.com/sabafshin-tech/nask/pull/106))
- *(ci)* Let cargo choose the gate job count by default ([#108](https://github.com/sabafshin-tech/nask/pull/108))
- *(core)* Hold and revalidate a move's re-anchor forward targets ([#109](https://github.com/sabafshin-tech/nask/pull/109))
- *(core)* Type scoped validate and lint from the register entry ([#121](https://github.com/sabafshin-tech/nask/pull/121))


### Dependencies


- *(deps)* Refresh rumdl/jsonschema and pin Node for parity ([#118](https://github.com/sabafshin-tech/nask/pull/118))
- *(deps)* Absorb the cargo group, refresh the toolchain, and adopt actions lock ([#91](https://github.com/sabafshin-tech/nask/pull/91))


### Documentation


- *(nask)* Correct the wiki guide sources to match actual behaviour ([#139](https://github.com/sabafshin-tech/nask/pull/139))
- *(nask)* Apply exhaustive wiki accuracy corrections ([#143](https://github.com/sabafshin-tech/nask/pull/143))


### Features


- *(core)* Bound every closed-log file at the append seam ([#82](https://github.com/sabafshin-tech/nask/pull/82))
- *(core)* Key the protection context on kind and register membership ([#95](https://github.com/sabafshin-tech/nask/pull/95))
- *(core)* Add placement conformance and one type-directory resolver ([#116](https://github.com/sabafshin-tech/nask/pull/116))
- *(core)* Support templated section names in doc-type manifests ([#123](https://github.com/sabafshin-tech/nask/pull/123))
- *(core)* Align readme default with the front-door skeleton ([#124](https://github.com/sabafshin-tech/nask/pull/124))
- *(core)* Read the closed archive across sealed segments ([#80](https://github.com/sabafshin-tech/nask/pull/80))
- *(core)* Add the closed-archive repair path with a total trigger ([#84](https://github.com/sabafshin-tech/nask/pull/84))
- *(nask)* [**breaking**] Resolve every reference unambiguously and keep document and issue ids collision-free ([#86](https://github.com/sabafshin-tech/nask/pull/86))
- *(core)* Add the managed_paths register and its loader ([#94](https://github.com/sabafshin-tech/nask/pull/94))
- *(core)* Refuse every write that would alter a registered file ([#96](https://github.com/sabafshin-tech/nask/pull/96))
- *(core)* Resolve a registered path as a managed doc ([#97](https://github.com/sabafshin-tech/nask/pull/97))
- *(core)* Serve a registered file from the doc listings ([#98](https://github.com/sabafshin-tech/nask/pull/98))
- *(core)* Import an out-of-root file as a managed doc ([#100](https://github.com/sabafshin-tech/nask/pull/100)) ([#97](https://github.com/sabafshin-tech/nask/pull/97)) ([#98](https://github.com/sabafshin-tech/nask/pull/98))
- *(core)* Scan the register for the graph and the index ([#101](https://github.com/sabafshin-tech/nask/pull/101)) ([#98](https://github.com/sabafshin-tech/nask/pull/98))
- *(core)* Create a document at a named destination ([#102](https://github.com/sabafshin-tech/nask/pull/102))
- *(core)* Declare per-type doc directories for create and import ([#117](https://github.com/sabafshin-tech/nask/pull/117)) ([#116](https://github.com/sabafshin-tech/nask/pull/116))
- *(core)* Honour declared placement and canonical identity on rename ([#120](https://github.com/sabafshin-tech/nask/pull/120))
- *(core)* Serve registered doc rename and vanished-source repair-links ([#122](https://github.com/sabafshin-tech/nask/pull/122))
- *(core)* Include registered docs in counts, overview, validate and lint ([#125](https://github.com/sabafshin-tech/nask/pull/125))
- *(core)* Add the managed doctor area and register repairs ([#126](https://github.com/sabafshin-tech/nask/pull/126))
- *(core)* Restore per-file typing for registered paths ([#130](https://github.com/sabafshin-tech/nask/pull/130))
- *(core)* Repair misplaced docs placement in the doctor layout area ([#132](https://github.com/sabafshin-tech/nask/pull/132))


### Miscellaneous


- *(nask)* Remove development-tracking residue from source and tests ([#85](https://github.com/sabafshin-tech/nask/pull/85))
- *(ci)* Run the gate test step with --no-fail-fast ([#133](https://github.com/sabafshin-tech/nask/pull/133))


### Refactor


- *(core)* [**breaking**] Retire archive eviction and retention ([#81](https://github.com/sabafshin-tech/nask/pull/81))


### Testing


- *(core)* Pin the move transaction's acquisition order and cut ([#115](https://github.com/sabafshin-tech/nask/pull/115))

## [0.1.0-beta.2] - 2026-11-16



### Bug Fixes


- *(core)* Bind the create slug allocation to its write under the vault flock ([#61](https://github.com/sabafshin-tech/nask/pull/61))
- *(core)* Bind doc create's path allocation to its write under the docs-directory flock ([#64](https://github.com/sabafshin-tech/nask/pull/64))
- *(core)* Keep every trashed doc via verified trash naming and locked restore keys ([#65](https://github.com/sabafshin-tech/nask/pull/65))
- *(core)* Acquire a move transaction's whole file-key set in one ascending pass ([#68](https://github.com/sabafshin-tech/nask/pull/68))
- *(core)* Bind the retitle slug scan to its write under the status-directory flock ([#63](https://github.com/sabafshin-tech/nask/pull/63))
- *(core)* Resolve move slugs under the destination status-directory flock ([#66](https://github.com/sabafshin-tech/nask/pull/66))


### Dependencies


- *(deps)* Pin patched versions for audit findings ([#76](https://github.com/sabafshin-tech/nask/pull/76))


### Documentation


- *(nask)* Author the README and re-enable the quick-start check ([#54](https://github.com/sabafshin-tech/nask/pull/54))


### Testing


- *(core)* Create the pooled issue fixture once to remove the slug race ([#59](https://github.com/sabafshin-tech/nask/pull/59)) ([#54](https://github.com/sabafshin-tech/nask/pull/54))

## [0.1.0-beta.1] - 2026-10-15



### Bug Fixes


- Small-fixes batch A (docs, cli, core, mcp) ([#21](https://github.com/sabafshin-tech/nask/pull/21)) ([#19](https://github.com/sabafshin-tech/nask/pull/19))
- *(cli)* Compare canonical containment in the init pinned-vault guard ([#22](https://github.com/sabafshin-tech/nask/pull/22))


### Dependencies


- *(deps)* Adopt mise as the tool manager ([#11](https://github.com/sabafshin-tech/nask/pull/11)) ([#10](https://github.com/sabafshin-tech/nask/pull/10))


### Documentation


- *(core,mcp)* Reword the element-op variant docs and correct the `list` mirror claims ([#20](https://github.com/sabafshin-tech/nask/pull/20))
- *(core,cli,mcp)* Refresh the comment-v2 docs, goldens and eval fixtures ([#35](https://github.com/sabafshin-tech/nask/pull/35))


### Features


- Add the nask-cli crate ([#5](https://github.com/sabafshin-tech/nask/pull/5))
- Fold the MCP server into the nask binary and contain the test scratch ([#12](https://github.com/sabafshin-tech/nask/pull/12))
- *(core,cli,mcp)* Add directed blocked_by/blocks edges with 1:1 ops and typed traversal ([#23](https://github.com/sabafshin-tech/nask/pull/23))
- *(core,cli,mcp)* Add the derived readiness predicate and the ready listing ([#24](https://github.com/sabafshin-tech/nask/pull/24))
- *(core,cli,docs)* Add the BLOCKED-* lint family and the doctor cycle check ([#25](https://github.com/sabafshin-tech/nask/pull/25))
- *(core,cli,mcp)* Add the opt-in dependency close guard (deps.close_gating) ([#26](https://github.com/sabafshin-tech/nask/pull/26))
- *(core,cli,mcp)* Fold issue_links into read and consolidate the comments surface ([#27](https://github.com/sabafshin-tech/nask/pull/27))
- *(core)* Store comment threads as anchored markdown elements ([#30](https://github.com/sabafshin-tech/nask/pull/30))
- *(mcp)* Reshape the element listing into elements with flat views ([#33](https://github.com/sabafshin-tech/nask/pull/33))
- *(core,cli,mcp)* Window the comment listing and extend the read views by kind ([#34](https://github.com/sabafshin-tech/nask/pull/34))


### Miscellaneous


- *(config)* Set the workspace version to 0.1.0-beta.1 ([#51](https://github.com/sabafshin-tech/nask/pull/51))


### Testing


- Make the workspace suite pass cleanly ([#10](https://github.com/sabafshin-tech/nask/pull/10))
- *(nask)* Make the man-page freshness check version-insensitive ([#56](https://github.com/sabafshin-tech/nask/pull/56))
