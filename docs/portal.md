# Portal

OIDC login, then everything a user needs for their machines. Server-rendered with askama + htmx;
the browser never talks to Kubernetes, and no page needs inline JavaScript or styles (CSP
`default-src 'self'`).

## Pages

| Page | Path | Who | What |
|---|---|---|---|
| Machines | `/` | user | list with live phase (SSE), create/edit, pause/resume, apply now, delete, kept volumes |
| Machine detail | `/machines/{name}` | user | daemon status, disk, file upload, Claude token, terminal links |
| Terminal | `/machines/{name}/terminal` | user (shell: per account/admin setting; login: allow-list) | xterm.js over a WebSocket proxied to `fleet-agent` |
| Agents | `/agents` | user | Multica agents on the account's runtimes, create/edit, agent environment, runtime sharing |
| Usage | `/usage` | user | usage windows of the configured provider plugins (see below) |
| Machine profiles | `/profiles` | user | read-only list of the admin-managed `MachineProfile`s, validity, "used by", example YAML |
| Agent environments | `/agent-envs` | user | variables + MCP servers per agent (`AGENT_ENV_PROFILE` in the agent's custom env) |
| Tokens & API keys | `/tokens` | user | token sets (Secrets) that machines attach with `envFrom`; values write-only |
| Account | `/account` | user | Multica key onboarding/replace, retention settings |
| Audit log | `/audit` | admin | the whole audit log with filters (action, who) |
| Admin | `/admin` | admin | all accounts (limits, shell), all machines (pause/delete), profiles, capacity per node |

## Identity and permissions

Login is OIDC (discovery, authorization code + PKCE S256 + nonce, RS256/ES256, claims from the
verified ID token only). The provider configuration (`portal.providers` in the chart →
`FLEET_PORTAL_OIDC_PROVIDERS_FILE`) maps claims and decides who may log in (`access`) and who is an
admin (`admins`). An empty `access` means everyone the provider authenticates.

The first step after login is linking a Multica key (`GET /api/me`). The `Account` is keyed by
`(issuer, subject)`; the key Secret lives in `fleet-system` and the controller copies it into the
account namespace. If `FLEET_PORTAL_REQUIRE_EMAIL_MATCH` is on, the Multica email must match the
OIDC email.

The portal acts with the user's own key against Multica, and only touches runtimes that appear in
`Machine.status.runtimes` of that account's machines — checked server-side before every write.

## Model picker for agents

`GET /api/agents` returns a free-text `model` field per agent. Typing model ids from memory is
error-prone, so the agents page offers a picker: an `<input list=…>` with a `<datalist>` of the
models the runtime's provider knows. It stays a free-text field on purpose (empty = the CLI's
default; an id that is not listed can still be typed).

The catalogue is configuration, not code: `FLEET_PORTAL_MODELS_FILE` (chart `portal.models`) is a
YAML mapping of runtime provider → model ids, `"*"` is the fallback, an empty list hides the
picker for that provider. Built-in defaults cover `claude` and `opencode`; adding a provider is one
more line in the values file.

## Usage plugins

The Usage page answers "how much of my plan is left". Each card is a plugin, declared in
`FLEET_PORTAL_USAGE_FILE` (chart `portal.usage`):

```yaml
plugins:
  - id: claude-code
    title: Claude Code
    description: Limits of the Claude Code subscription.
    tokenSet: claude                      # token set on the Tokens page
    tokenKey: CLAUDE_CODE_OAUTH_TOKEN     # variable inside it
    url: https://api.anthropic.com/api/oauth/usage
    headers: {anthropic-beta: oauth-2025-04-20}
    windows:
      - {label: 5 hours, path: /five_hour, used: utilization, resetsAt: resets_at}
      - {label: 7 days, path: /seven_day, used: utilization, resetsAt: resets_at}
```

- The portal reads the token from the account's token set (`tok-<account>-<set>` in
  `fleet-system`), sends it to the plugin's `url` and maps the JSON answer onto `windows`
  (`path` = JSON pointer, `used` / `limit` = field names; without `limit`, `used` is a percentage).
- A plugin without `url` is listed as "not configured" — that is how a provider whose endpoint an
  admin still has to fill in appears. A missing token set says which token set to create.
- Nothing is cached; the page fetches on load (10 s request timeout) and shows the provider's error
  message if a request fails.
- Built-in defaults: **Claude Code** (Anthropic's OAuth usage endpoint — the numbers behind the
  Claude Code status line) and an **OpenCode Go** template that needs `url` set.

Adding a provider needs no Rust code and no image build: one more list entry plus, if it uses
another token, a token set on the Tokens page.

## Audit log

Every security-relevant action is an `audit::Event` (time, actor identity, email, action, target,
detail). Events go to the log (target `audit`) and, if `FLEET_PORTAL_AUDIT_DIR` is set (chart
`portal.auditLog`), to daily JSONL files `audit-YYYY-MM-DD.jsonl` on a PVC. Files older than
`FLEET_RETENTION_AUDIT_LOG` (default `90d`) are pruned when the day changes.

Actions: `login`, `account.create`, `account.key.replace`, `machine.create/update/pause/resume/apply-now/delete/upload`,
`volume.delete`, `terminal.open/close`, `token.save/delete`, `env-profile.save/delete`, `agent.create/update`,
`runtime.sharing`, `admin.account`, `admin.machine.pause/resume/delete`.

The audit log has its own page (`/audit`, admins) with filters for action and actor and the newest
500 events; the Admin page links to it instead of duplicating the table.
