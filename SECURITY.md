# Security Policy

## Reporting a Vulnerability

If you discover a security vulnerability in **Agent Awake**, please do **not** open a public GitHub Issue with exploit details.

Instead, please report it privately using **GitHub Security Advisories** ("Report a vulnerability" under the repository's **Security** tab), or contact the maintainers directly. Please include:

- A clear description of the vulnerability and potential impact
- Steps to reproduce or a minimal proof of concept
- Your Windows version and Agent Awake version (`agent-awake --version`)

We will acknowledge receipt as quickly as possible and coordinate a fix before public disclosure.

---

## Security & Privacy Design Principles

Agent Awake is designed as a strictly local, minimal-privilege Windows utility:

1. **No Network Server or Remote Control**: Agent Awake opens **zero** TCP/UDP listening ports, runs no embedded web server, and sends **zero** telemetry or analytics.
2. **Current-User IPC Isolation**: Inter-process communication uses a Windows Named Pipe protected with an explicit per-user SDDL DACL (`D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;<CURRENT_USER_SID>)`), rejecting connections from other local users.
3. **No Privilege Escalation & No Sandbox Bypass**:
   - Runs under standard non-administrator user privileges.
   - Never bypasses Codex `/hooks` user trust verification.
   - Never passes `--dangerously-bypass-approvals-and-sandbox`, `--dangerously-skip-permissions`, or equivalent flags during auto-resume.
4. **Safe Configuration Handling**:
   - Creates timestamped backups (`*.agent-awake-backup`) before merging Hook entries.
   - Never overwrites user Hooks, MCP servers, credentials, or unrelated Windows scheduled tasks.
   - Only manages scheduled tasks inside its own `\AgentAwake\` namespace.
5. **Minimal Persisted Context**: Pending auto-resume records store only non-sensitive metadata (client type, session ID, working directory, reset time, retry counter) and never store API keys, OAuth tokens, cookies, or SSH keys.
