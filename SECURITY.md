# Security Policy

## Supported versions

Archer has not made a release yet. Until it does, only the `main` branch is supported.

## Reporting a vulnerability

Please do not report security problems in public issues.

Report them privately through GitHub: open the repository's **Security** tab and choose
**Report a vulnerability**
([direct link](https://github.com/ArshanKaudinya/archer/security/advisories/new)).

Include what you found, how to reproduce it, and what an attacker could do with it. You can
expect an acknowledgement within a week.

## What counts

Archer reads source code and project files that may come from untrusted places, and it runs
with your user's permissions. Reports in these areas are especially welcome:

- A repository's contents causing Archer to run commands or write outside its own data
  folders.
- Text in reviewed code or project files changing what Archer does (prompt injection that
  leads to more than a wrong finding).
- Code, findings or notes leaving the machine without the user opting in.
- Archer's local socket or data files being readable by other users on the machine.
