# Security policy

## Report a vulnerability

Report it privately: open the repository's **Security** tab on GitHub and choose **Report a vulnerability**. Don't open a public issue.

Say which version you run (`scry --version`), what an attacker can do and how to reproduce it. scry's data holds your prompts, code and secrets, so use invented data in the report and never attach a database, a backup or a log from your own install.

Expect a first answer within 14 days. Only the newest release gets security fixes.

We fix vulnerabilities in private, then publish a security advisory. We'll credit you in the advisory unless you ask to stay anonymous.

## Verify a release

Once we publish a release, GitHub locks its tag to a commit and prevents changes to the attached files. Replace `<tag>` with the release tag, including the leading `v`.

```bash
gh release verify <tag> -R Amorphic-Labs/scry
```

This checks GitHub's signature on the record of the tag, commit and file checksums. It doesn't check your local download or prove which source code the binary was built from.

## What scry protects against

scry is made for one person on a machine they control.

- Its web app, API and MCP server have no login. Any user or program on the machine that can reach port 4320 can read and delete every stored session and show the secrets the app masks.
- They listen on `127.0.0.1` only. So that a website you visit can't read them through your browser, the API refuses a request whose `Host` header names anything but this machine or a name under Tailscale's own domain, and the MCP server refuses a request with an `Origin` header.
- Prompts, responses, tool output and any secrets in them are stored as plain text, in databases and backups that only your user account, `root` and members of the `docker` group can open.
- The app masks the secret formats scry recognises, except in a hook's command, a branch name, a folder path or the title of a session or pull request. Masking protects against someone reading over your shoulder. It doesn't protect against a program that can reach the port.

These are known limits, so a report that only restates one of them isn't a vulnerability. A way around any of the protections above is one. So is anything that lets a website, another machine or the content of a session run code or read data through scry.

## Container access

ClickHouse and Postgres share a Docker network called `scry`. Docker publishes their ports only on `127.0.0.1`.

The OpenTelemetry Collector shares the host's network so it can reach scry and ClickHouse on `127.0.0.1`. It listens only on that address.

The collector runs as `root` inside its container. The image's default user can't write to a new queue volume, and the image has no shell to change the volume's owner.
