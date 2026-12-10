# Security policy

Fiscenvo handles financial and tax data, so we treat security reports as our highest priority.
The design is described in [docs/SECURITY-MODEL.md](docs/SECURITY-MODEL.md).

## Supported versions

Security fixes are released for the latest minor version on the `main` branch.

## Reporting a vulnerability

**Please do not open a public issue.** Use GitHub's
[private vulnerability reporting](https://docs.github.com/en/code-security/security-advisories/guidance-on-reporting-and-writing-information-about-vulnerabilities/privately-reporting-a-security-vulnerability)
("Security" tab → "Report a vulnerability") on this repository.

Please include:

- affected version or commit and deployment details (reverse proxy, environment flags);
- steps to reproduce or a proof of concept;
- impact as you understand it (data exposure, privilege escalation, session takeover, …).

What to expect:

| Step | Target time |
| ---- | ----------- |
| Acknowledgement | 3 business days |
| Initial assessment and severity | 7 business days |
| Fix for critical / high issues | 30 days |
| Public advisory and credit (if you want it) | after a fix is released |

## Scope

In scope: the server (`backend/`), the web app (`web/`), the cryptographic design, the Docker image,
and the PINT AE output (for example, documents that pass our checks but carry wrong tax data).

Out of scope: denial of service by volume, findings that require a compromised operator or a
malicious browser extension with full page access, missing headers on non-production setups, and
reports produced only by automated scanners without a demonstrated impact.

## Safe harbour

We will not pursue legal action for research that is done in good faith, avoids privacy violations
and service disruption, uses only accounts you own, and is reported to us privately first.
