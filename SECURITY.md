# Security

## Reporting a problem

Please do not open a public issue or pull request for a security problem. Report it privately on GitHub: **Security → Report a vulnerability** in this repository, or <https://github.com/wrapt-sh/wrapt/security/advisories/new>.

Tell us what an attacker can do, how to reproduce it, and the version or commit you used. Use invented data; do not include real people's data or real keys.

We answer in the report, keep you posted there, and name you in the advisory unless you prefer otherwise.

## Which versions get fixes

The newest release, and `main`. There is no packaged release yet, so for now that means `main`.

## Good to know

- Agents run in a sandbox and never receive the secrets of an instance. A way around that is a security problem.
- So is a way to read or change data that a person, a token or an agent has no right to.
- Please test only on an instance of your own.
