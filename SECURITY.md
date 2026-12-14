# Reporting a security issue

RabbitHole is an experimental browser. Avoid sensitive accounts and personal
data. Use a clean, temporary profile for reproductions. The
[process model and its limits](docs/multiprocess.md#process-model) describe
which builds and commands isolate web content.

## Contact

Open the repository's [Security tab](https://github.com/i234dev/RabbitHoleBrowser/security).
If **Report a vulnerability** is available, use it to start a private report.
GitHub describes [how private reporting works](https://docs.github.com/en/code-security/security-advisories/guidance-on-reporting-and-writing-information-about-vulnerabilities/privately-reporting-a-security-vulnerability).

If the button is absent, [open an issue](https://github.com/i234dev/RabbitHoleBrowser/issues/new)
with the title **Private security contact requested**. The only information
needed there is a request for a maintainer to arrange a private channel.
Wait for that channel before sharing technical details. Public issues, pull
requests and CI logs are visible to everyone.

## What to include privately

- The full browser version or commit, operating system and CPU architecture.
- The command or interface used, the renderer mode shown on `about:version`
  and any changes to the default settings.
- The expected and observed behavior, possible impact and a small reproduction
  using synthetic data, if available.
- Whether the issue is reproducible with a fresh profile and default settings,
  if you can check this safely.

Remove credentials, personal URLs, cookies, account identifiers, local paths
and profile data. Keep full dumps and raw traces private unless the maintainer
asks for a specific, sanitized excerpt.

## Triage and updates

Reports against the latest release and current `main` are the most useful.
For older builds, include the last version known to work. Priorities include
sandbox failures, exposure of another site's data, unsafe local file access
and memory safety errors. Please coordinate disclosure with the maintainer
so affected users can update.

There is no guaranteed response time, fixed security release schedule or
backport commitment. Check the [changelog](CHANGELOG.md) for merged changes
and the [published releases](https://github.com/i234dev/RabbitHoleBrowser/releases)
for available updates. A change on a validation branch can still fail testing.
