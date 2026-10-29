# Security policy

## Supported versions

panoptest is pre-1.0. Only the latest 0.x release receives security fixes;
a fix ships as a new release, not as a backport to older ones.

| Version | Supported |
|---|---|
| latest 0.x release | yes |
| anything older | no |

## Reporting a vulnerability

Please report a vulnerability privately, through GitHub's private
vulnerability reporting: on the repository's **Security** tab, choose
**Report a vulnerability**. Do not open a public issue, pull request or
discussion for it.

Include what you can of: the panoptest version (`panoptest --version`), your
OS, the registry (`panoptest.toml`) or MCP call that triggers the problem,
and what an attacker gains. A minimal reproduction helps most.

You will get an acknowledgement on the report, and we will keep you
updated there while we work on a fix and agree a disclosure date with you.

## Scope

panoptest runs the commands its registry names, as the user who starts it:
a `panoptest.toml` is code, and running one you do not trust is running
that code. Reports about what a trusted registry's own commands can do are
out of scope. In scope are, for example: a way for a suite parameter or an
MCP call to run something the registry does not name, or to read or
write outside the run store through `output` / `get_output`. A wrong
verdict is a bug: report it as an issue.
