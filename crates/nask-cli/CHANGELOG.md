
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
