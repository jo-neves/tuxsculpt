# Security policy

`tuxsculpt` is designed to run as root and change disks, so security reports get priority.

## Report a vulnerability

**Don't open a public issue.** [Report it privately on GitHub](https://github.com/jo-neves/tuxsculpt/security/advisories/new) instead. Only you and the maintainers can see the report.

Include:
- What an attacker could do.
- The steps to reproduce it, with the smallest config that shows it.
- The `tuxsculpt` version, and the OS or distro.

Remove passwords, keys and tokens from configs and logs first. `tuxsculpt report` does this for the values it recognizes.

## Supported versions

Only the latest release gets security fixes. There is no release yet, so report problems in the `master` branch.

## What counts

Examples:
- A config that runs code or erases data without the required confirmation.
- Secrets written to a log, a crash file, a problem report, the plan or the installed system's state file.
- A download used without checking its signature or hash.

Problems in the distros and tools that `tuxsculpt` runs belong to those projects, unless `tuxsculpt` uses them unsafely.
