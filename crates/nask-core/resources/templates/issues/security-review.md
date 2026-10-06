# {{ title }}

**Created**: {{ created_date }}

## Review scope

<Describe the scope — what code, configurations, dependencies, or infrastructure is being reviewed. List files, modules, or components.>

## Threat model

**Assets:**

- <Asset 1, e.g., user credentials>
- <Asset 2, e.g., encryption keys>

**Trust boundaries:**

- <Boundary 1, e.g., host to VM>
- <Boundary 2, e.g., network to local>

**Attack surface:**

- <Surface 1, e.g., block device passthrough>
- <Surface 2, e.g., vsock control channel>

## OWASP Top 10 checklist

| Category | Status | Notes |
| --- | --- | --- |
| A01: Broken Access Control | <check> | |
| A02: Cryptographic Failures | <check> | |
| A03: Injection | <check> | |
| A04: Insecure Design | <check> | |
| A05: Security Misconfiguration | <check> | |
| A06: Vulnerable Components | <check> | |
| A07: Auth Failures | <check> | |
| A08: Data Integrity Failures | <check> | |
| A09: Logging Failures | <check> | |
| A10: SSRF | <check> | |

## Supply chain security

- [ ] All dependencies are pinned to specific versions
- [ ] Checksum or SHA verification for downloaded artifacts
- [ ] No deprecated or end-of-life dependencies
- [ ] Dependency scanning is configured
- [ ] SBOM can be generated for the release

## Secure coding checklist

- [ ] All external inputs are validated (type, range, format)
- [ ] No unsanitized input reaches shell commands
- [ ] Path traversal is prevented
- [ ] No dynamic code evaluation
- [ ] Error messages do not leak sensitive information
- [ ] Standard crypto libraries only (no custom crypto)
- [ ] TLS 1.2+ for network communication
- [ ] Secrets are not hardcoded
- [ ] Temp files use secure random paths
- [ ] File permissions are restrictive

## Privilege and sandbox assessment

- [ ] Principle of least privilege applied
- [ ] Sandbox or seccomp rules restrict syscalls
- [ ] Capability dropping where possible

## Findings

| ID | Severity | Category | Location | Description | Fix |
| --- | --- | --- | --- | --- | --- |
| SEC-001 | <severity> | <category> | <file:line> | <description> | <suggested fix> |

## False positives and accepted risks

| ID | Description | Rationale | Reviewer |
| --- | --- | --- | --- |
| FP-001 | <description> | <rationale for accepting risk> | <reviewer> |

<Links to CVE databases, security tool outputs, hardening guides, related security issues.>
