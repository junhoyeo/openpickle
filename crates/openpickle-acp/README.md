# openpickle-acp

Native Rust [Agent Client Protocol (ACP v1)](https://agentclientprotocol.com) server and CLI for
[Pickle](https://pickle.com), built on [`openpickle-api`](../openpickle-api).

Use Pickle directly inside **T3 Code**, **Zed**, or any ACP v1 client without interfering with
your phone or the `openpickle` desktop app.

## Key properties

- **Isolated session store.** Stores its single-use refresh token in
  `$XDG_DATA_HOME/openpickle/acp-session.json` (`0600`) with an exclusive `acp-session.lock`,
  completely separate from the desktop app's `session.json` so both can run side by side.
- **Real-time streaming + safe fallback.** Streams `agent_message_chunk`, tool activity, and
  subagent progress over Pickle's SSE stream, falling back automatically to `history/delta` when
  SSE drops or skips an event.
- **Interactive `agent_request` cards via ACP permissions.**
  - `choice` cards surface every option via `session/request_permission` and submit your selection
    to `/v1/chat/requests/{id}/answer` without retrying failed approvals as ordinary chat messages.
  - High-risk `card` confirmations (payments, external sends, phone calls, account changes) are
    **never** auto-approved and require explicit user approval.
  - Enter verification codes only in the Pickle phone app, never in a chat reply.
  - `login` cards never collect site passwords in chat; they direct you to Pickle's app vault or
    live browser view.
  - Dead cards already settled in `card_states` are filtered out automatically.
- **Linux / Omarchy Kakao OAuth support.** `openpickle-acp login --method kakao` temporarily
  registers `x-scheme-handler/kakao41aae57a320049f89503212f8452b399` on Linux, captures the
  callback over a private `0600` Unix socket, and also accepts a manually pasted redirect URL or
  code.

## Quick start

```sh
# 1. Build & install
cargo build --release -p openpickle-acp
install -Dm755 target/release/openpickle-acp ~/.local/bin/openpickle-acp

# 2. Sign in (SMS or Kakao)
openpickle-acp login --method sms
# or:
openpickle-acp login --method kakao

# 3. Register in T3 Code (~/.t3/userdata/settings.json, respects $T3CODE_HOME)
openpickle-acp install-t3

# 4. Verify health
openpickle-acp doctor
```

## CLI commands

| Command | Description |
| --- | --- |
| `openpickle-acp` / `openpickle-acp serve` | Run the ACP v1 JSON-RPC 2.0 server over stdio. |
| `openpickle-acp login --method sms\|kakao\|google` | Authenticate and save an isolated ACP session. |
| `openpickle-acp status` | Show current login, character, room, and usage summary. |
| `openpickle-acp doctor` | Check binary path, session file permissions, lock state, and T3 Code registration. |
| `openpickle-acp install-t3 [--unregister] [--dry-run] [--settings PATH] [--bin-path PATH]` | Register `openpickle-acp` under `providerInstances.pickle-acp` in T3 Code settings (creates a backup first). |
| `openpickle-acp logout` | Remove the local ACP session file. |

## Slash commands inside ACP sessions

- `/status` — Show active character, room, and usage counters.
- `/rooms` — List available Pickle chat rooms (`room_id` and role).
- `/handoffs` — Show active and recent Pickle background tasks / phone handoffs.
- `/search <query>` — Search message history on Pickle's server.
- `/history` — Display recent messages in the active room.
- `/doctor` — Print live ACP driver diagnostics.
