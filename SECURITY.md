# Security policy

**Report security issues privately.** Do not post exploit details, passwords or malicious archives in public issues.

## How to report

1. Use the repository host's private vulnerability reporting or advisory channel if available.
2. Otherwise, contact a maintainer privately through a channel listed on their profile.
3. If neither is available, open a public issue asking only for a private contact.

Include the version or commit, archive format, operation, expected and observed behavior, impact, and any suggested mitigation. Share a minimal reproducer privately if possible. Remove unrelated personal data from samples, paths and extracted content.

## Scope and support

| Area | Policy |
| --- | --- |
| Supported versions | The latest release and `main`. Older releases are not maintained separately unless their release notes say otherwise. |
| In scope | Parsers, decoders, extraction paths, resource limits, cryptographic handling, archive rewrite integrity, destructive CLI operations, and native and WASI bindings. |
| Other products | Report issues in the proprietary RAR or WinRAR products directly to their vendor. |

Maintainers coordinate validation, remediation, release timing and public disclosure with the reporter. There is no fixed response-time guarantee.
