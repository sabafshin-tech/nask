# {{ title }}

**Created**: {{ created_date }}

## Review scope

<Describe the scope — what code, features, or changesets are being reviewed. List files, modules, or functional areas.>

## Review type

- [ ] **Code review** — logic correctness, edge cases, style
- [ ] **Functional review** — feature works as specified
- [ ] **Regression review** — existing functionality not broken
- [ ] **Performance review** — no performance regressions
- [ ] **Integration review** — components work together correctly

## Files under review

| File | Lines changed | Risk level | Notes |
| --- | --- | --- | --- |
| `<path/to/file>` | <count> | <High/Med/Low> | <notes> |

## Functionality checklist

- [ ] Feature works per specification
- [ ] All acceptance criteria from parent issue are met
- [ ] Happy path works correctly
- [ ] Error states are handled gracefully
- [ ] Edge cases are covered (empty input, boundary values)
- [ ] UI and UX are consistent (if applicable)

## Code correctness checklist

- [ ] Logic is correct for all branches
- [ ] No off-by-one or boundary errors
- [ ] Error handling is complete (no silent failures)
- [ ] Resource cleanup is proper (no leaks)
- [ ] Concurrency safety (no races, deadlocks, or starvation)
- [ ] Null and nil safety (no unexpected dereferences)

## Test coverage checklist

- [ ] Unit tests cover all new and modified functions
- [ ] Integration tests cover key workflows
- [ ] Edge cases have test coverage
- [ ] Error paths are tested
- [ ] Tests are deterministic (no flaky tests)

## Lint and style checklist

- [ ] Code passes linter
- [ ] Code follows project style guide
- [ ] No commented-out code
- [ ] No TODO or FIXME without linked issue

## Performance checklist

- [ ] No obvious performance anti-patterns
- [ ] No N+1 queries or excessive allocations
- [ ] Memory usage is reasonable

## Findings

| ID | Severity | Category | File:Line | Description | Suggested fix |
| --- | --- | --- | --- | --- | --- |
| QA-001 | <severity> | <category> | <file:line> | <description> | <fix> |

## Overall assessment

| Aspect | Rating (1-5) | Comments |
| --- | --- | --- |
| Correctness | | |
| Test coverage | | |
| Code quality | | |
| Performance | | |
| Documentation | | |

**Recommendation**: <Approve / Conditional approve / Request changes>

<Additional context, test results, links to related reviews, automation output.>
