<p align="center">
  <img src="assets/gray-logo.svg" alt="gray" width="96">
  <img src="assets/modelcontextprotocol.svg" alt="modelcontextprotocol" width="96">
</p>
<h1 align="center">gray-mcp</h1>
<p align="center">Two plugins for gray: Model Context Protocol, and Bots.</p>
<p align="center">
  <a href="https://github.com/vstaln/gray-mcp/blob/main/LICENSE"><img alt="MIT License" src="https://img.shields.io/badge/license-MIT-blue.svg"></a>
  <img alt="gray plugin" src="https://img.shields.io/badge/gray-plugin-7aa2f7.svg">
  <img alt="rust" src="https://img.shields.io/badge/built%20with-rust-orange.svg">
</p>

[Model Context Protocol](https://modelcontextprotocol.io) for
[gray](https://github.com/vstaln/gray), as a sidecar plugin (wire v1.3).
One binary, both directions:

- **Client**: servers listed in `~/.gray/mcp.json` and the project's
  `.mcp.json` become gray tools named `mcp__<server>__<tool>`, published
  live — tools appear when a server connects, vanish when it drops, and a
  server's `tools/list_changed` refreshes the model's tool set between
  turns. Image and blob results reach the model as media, not text.
- **Server**: `gray mcp serve` is a stdio MCP server exposing gray itself
  (`gray_prompt`, `gray_sessions`, `gray_session_read`), so Claude
  Desktop, Cursor or another gray can drive the agent.

Three surfaces, one argument syntax:

- **Tools `mcp__*`** — the agent calls them like built-ins.
- **`/mcp …`** inside a session, over `command/run`.
- **`gray mcp …`** on the command line (the host `exec`s this binary, so
  it works with no agent running).

Needs a gray build that speaks plugin protocol 1.3 (`gray plugin check`
tells you).

## Install

```sh
cargo install --path . --locked
gray plugin check ~/.cargo/bin/gray-mcp
gray plugin install ~/.cargo/bin/gray-mcp
```

`manifest` answers the install probe, so one install wires the sidecar,
`/mcp` and `gray mcp`. The plugin declares one capability, `host.ask`
(ask you a blocking question in the middle of a tool call) — grant it at
the install prompt so project-server consent can actually ask you;
`gray plugin capabilities mcp` shows the state. Ungranted, project
servers are denied without asking.

## Release tarball

Seats and other glibc-2.36 hosts (Debian bookworm) can only run a static
binary — a plain `cargo build --release` links against the build machine's
glibc and dies at exec with `GLIBC_2.39 not found`, which gray reports as
"sidecar child closed stdout". `scripts/release-tarball.sh` builds the
`x86_64-unknown-linux-musl` target with `cross`, refuses a non-static
result, and writes `dist/gray-mcp-<version>.tar.gz` plus its sha256 for the
registry row.

## Configuration

`~/.gray/mcp.json` is the user file; `<cwd>/.mcp.json` is the project
file (all `~/.gray` paths follow `$GRAY_HOME`). Same shape as Claude
Code's `mcp.json`:

```json
{
  "mcpServers": {
    "fs":  {"command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "/tmp"]},
    "api": {"url": "https://mcp.example.com/mcp",
            "headers": {"Authorization": "Bearer ${MCP_TOKEN}"}},
    "opt": {"command": "my-server", "timeout": 60, "disabled": false}
  }
}
```

- Each entry is either **stdio** (`command`, optional `args`, `env`,
  `env_file`) or **streamable HTTP** (`url`, optional `headers`) — exactly
  one of `command` / `url`.
- `env_file` (stdio only): path to a `KEY=VAL` dotenv-style file merged
  into the spawned process environment — secrets live in the file, not in
  this JSON. `env` keys win on conflicts; `~` expands to `$HOME`.
- `timeout`: seconds per call, default 3600, clamped to 1–3600.
- `disabled`: keep the entry, never connect.
- `${VAR}` expands from the environment in `command`, `args`, `env`
  values, `env_file`, `url` and `headers` values. An unset variable invalidates that
  entry: it is skipped with a warning, nothing else breaks.
- Both files merge; project wins on a name clash. Invalid entries are
  skipped with a warning, never fatal.

## Consent

User-file servers run unconditionally. A server from a project
`.mcp.json` runs only after you allow it once: on session start the
plugin asks through `host/ask` (up to 3 servers per dialog), `Allow`
starts it and is remembered, `Deny` skips it for the session. Consent is
stored in `~/.gray/mcp/consent.json` as SHA-256 keys of
`project dir + server name + canonical unexpanded entry` — editing the
entry asks again, and secrets pulled in by `${VAR}` never reach disk.
`gray mcp allow <name>` and `/mcp allow <name>` grant the same consent
from the command line or inside a session.

## `/mcp` in a session

```text
/mcp                  # every configured server and its state:
                      #   connecting / awaiting consent / ready (N tools)
                      #   / failed: … / denied / disabled
/mcp reload           # re-read both config files
/mcp allow <name>     # consent + start a project server
/mcp tools            # the flattened tool table
/mcp doctor [--deep] [name]  # pre-flight checks (below)
```

## `gray mcp` on the command line

```sh
gray mcp list [--json]                  # servers, source, consent state, warnings
gray mcp add <name> -- <cmd> [args…]    # stdio server into ~/.gray/mcp.json
gray mcp add <name> --url <https://…> [--header K=V]…
gray mcp add <name> --project -- <cmd>  # write ./.mcp.json instead
gray mcp add … --env K=V --timeout 60   # stdio env vars, per-call timeout
gray mcp remove <name> [--project]
gray mcp allow <name>                   # consent for a project server
gray mcp tools                          # connect to allowed servers, list tools
gray mcp doctor [--deep] [name]         # static config checks; --deep launches
                                        #   each stdio server and lists tools
gray mcp serve                          # stdio MCP server (below)
```

## Doctor

`gray mcp doctor` (also `/mcp doctor` in a session, and the `mcp_doctor`
tool — `{name?, deep?}` — published alongside the MCP tools) static-checks
every configured server *before* connecting: stdio command on PATH, URL
parses as http(s), `~`/absolute arg paths exist, and no hardcoded secrets
in `env`/`headers` (`${VAR}` indirection is the right shape). One
`ok | warn | fail` row per server. `--deep` then launches each stdio server
and lists its tools (30s each, sequential), flagging suspiciously-named
tools (`exec`, `shell`, `eval`, `rm`, `delete`, `write_remote`).
Report only — it never edits the config.

## Tool naming

`mcp__<server>__<tool>`: each half is sanitised to `[A-Za-z0-9_]`, the
whole name capped at 64 chars, collisions suffixed `_2`, `_3`, … The
model sees these as ordinary tools; call failures come back as `is_error`
results, and a server that drops is reconnected with backoff.

## `gray mcp serve` — gray as an MCP server

A stdio MCP server for clients that speak MCP (Claude Desktop, Cursor,
another gray). Three tools:

- **`gray_prompt`** — runs `gray -p <prompt> --json` and returns the
  final answer ending in `[session_id: …]` (structured content also
  carries `session_id`, `text`, `usage`). Pass `session_id` to continue a
  conversation — calls on the same id are serialised, so they queue
  rather than hit a locked session — and `cwd` to choose the working
  directory. A run is killed at 600 s, and emits progress notifications
  every 10 s when the client sent a progress token. The agent binary is
  `gray` on `PATH`, or `$GRAY_BIN`.
- **`gray_sessions`** — recent sessions, newest first: id, model, working
  directory, start time. `limit` (default 20).
- **`gray_session_read`** — one transcript as `role: text` lines.
  `session_id`, `last` (default 20 messages).

Claude Desktop / Cursor-style config:

```json
{
  "mcpServers": {
    "gray": {"command": "gray", "args": ["mcp", "serve"]}
  }
}
```

## Bots

Bots is a plugin of its own, called `bots`, built from this repository as the program
`gray-bots`. It does not need the `mcp` plugin. Its release file is
`gray-bots-<version>.tar.gz`.

```sh
cargo install --path . --locked --bin gray-bots
gray plugin install ~/.cargo/bin/gray-bots
```

If you had Bots inside the `mcp` plugin, everything is still there once `bots` is
installed: your bots, their chats, the connections and the always-on server.

**Bots** in Gray's sidebar lists two kinds of bots together: bots of your own, and bots
of other apps. Each has its picture, its last message and the time. The ones that need
you come first, and the sidebar says how many they are, like `2 need you`. Press a bot
and its chat opens next to the list.

![Your own bots and bots of other apps](assets/bots.png)

![The same in the dark](assets/bots-dark.png)

### Bots of your own

**New bot** makes one, and so does asking Gray in any chat. A bot has a name, a job
and a chat of its own, which stays out of your other chats. With a time like `every 1h`,
`weekdays 9:00` or `every monday 6pm` it does its job by itself, also while Gray is
closed, as long as the gateway runs (`gray gateway install`). It stops for the day after
24 runs unless you set another limit, and **Pause** stops it until you resume it.

![One bot and its chat](assets/one-bot.png)

When a job ends in a question, the bot waits for you. Its next time only asks the same
thing again and then the schedule stands still, so nothing buries the question and it
spends nothing more. Tap an answer, or write one, and the bot goes on with that job
from where it stopped and keeps its schedule again.

**Change** shows the bot large, and sets how it looks: form, color, mark, top, foot and room, in concrete or in
thread. Write what you want next to **Ask AI** to have it designed for you. The tools
behind this are `bot_list`, `bot_guide`, `bot_make` and `bot_change`.

#### A second bot checks the work

Under **Change**, **Check** picks another of your bots that looks at this one's work
before you see it, or you ask for that in a chat. The bot hands over its whole answer
with `bot_check`. The other one looks for itself, in a chat of its own that you don't
see, and either passes it or says what to fix. After three looks the bot answers
anyway, and says what the other still objects to. The bot's page shows how the last
check went. Each check uses your model, so nothing is checked until you pick a bot.

![Picking the bot that checks](assets/bot-check.png)

#### Share a bot

Press **Share as a file** on a bot's page, or run `gray bots share NAME`. That saves a small
`.bot.json` file with the bot's name, look, job, when it works and the plugins it needs. It never
holds chats, memory or keys, and a job with something that looks like a key, an email address or a
folder on your computer is not saved.

To add one, ask Gray to, or run `gray bots take FILE`. You see its whole job first. It works only when
asked until you press **Turn on**. A file with anything else in it is turned down.

| Key | What it is |
| --- | --- |
| `gray_bot` | `1`, the version of this format |
| `name` | up to 40 letters |
| `job` | its instructions, up to 400 letters |
| `about` | what it does, in one line, optional |
| `look` | how it is drawn, optional |
| `when` | when it wants to work by itself, like `daily 9am`, optional and off at first |
| `needs` | names of the plugins it can't work without, optional |
| `by` | who made it, optional |

Your bots are in `~/.gray/mybots`, one folder each, and a bot you remove is kept in
`~/.gray/mybots/.removed`. Bots from the older `mybots` plugin show up here by
themselves. The page then offers to remove that plugin, which leaves the bots alone.

The list needs a Gray whose live pages can hold a chat. On an older one the Bots page
lists the connections alone.

### Bots of other apps

Other AI assistants can message Gray, and Gray can ask them questions. Any
bot that speaks MCP over HTTP works. **Connect** above the list has all of this.

**Adding.** `gray bots add NAME` accepts any name and prints how to connect
the bot. A known name such as `hermes` or `dots` picks its setup steps;
`--kind ID` picks them for a bot with another name. A bot on this computer
connects to `http://127.0.0.1:7865/mcp`. An online bot needs a public https
address. Connect opens one with `cloudflared` after you agree, but that address
closes with the bot server and changes each time it starts, and online bots must
then be connected again.

**An address that stays.** `gray bots url --tailscale`, or Turn on under Connection
settings, opens one with Tailscale that stays the same after a restart. It is off
until you turn it on, and needs Tailscale on this computer and an account there.
Tailscale asks once to allow public addresses. `gray bots url --clear` closes it.
`gray bots url ADDRESS` saves an address of your own instead.
`gray bots setup NAME` shows the steps again.

**Signing in.** When an online bot signs in, its browser page shows a number
and the Bots page asks you to allow it. Press Allow only if the numbers
match; the browser then continues by itself. `gray bots pair NAME` still
makes a pairing code for use on a browser away from this computer.

**Presets.** Add your own kinds in `~/.gray/bots/presets.json`, a list that
is merged over the built-in one by `id`:

```json
[{"id": "mybot", "name": "My Bot", "aliases": ["mb"], "place": "computer",
  "wake": "webhook",
  "steps": "Add the server {url} with the token {token}.",
  "wake_steps": "Run gray bots webhook {name} URL --secret SECRET."}]
```

`place` is `computer` or `online` and `wake` is `events`, `webhook` or
`checks`. The steps may use `{url}`, `{token}`, `{code}` and `{name}`.

**One message.** `gray bots connect NAME`, or Connect on the Bots page, adds the
bot and starts the server. Then it depends on the bot:

- Hermes and OpenClaw: Gray runs their own setup commands.
- Grok Bot: Gray opens it with a setup message typed, and you press Send.
- Meta Muse and any other bot on this computer: Gray copies the message, and you
  send it in a chat with the bot.
- Claude and Poke: Gray opens their connector form filled in. For ChatGPT and Manus, Gray
  copies its address and opens the site.

The message asks the bot to add Gray and sign in. Press Allow on the Bots page if
both show the same number. No token is involved.

**Testing and turning off.** `gray bots test NAME` says whether the bot reaches
Gray and whether Gray gets an answer back. A new connection starts with this test.
For a bot that Gray cannot wake, it gives you a line to send to the bot. `gray bots
off NAME` stops both ways, cancels the bot's access and takes Gray out of the
settings of Hermes or OpenClaw.

![A bot asks to connect](assets/bot-wants-to-connect.png)

![Both ways tested](assets/both-ways-work.png)

A preset may add `program`, `before`, `connect` (lists of arguments, never a shell),
`input` (what each `connect` command reads), `connect_wake`, `wake_input`, `turn_off`,
`turn_off_input`, `a2a` (its usual address), `calls_in`, `message` (the setup message),
`open`, `open_ready` (an address that fills in `{message}` or `{url}`), `hosts` (other
sites the bot signs in from), `wake_url` (its wake address, when it is the same for everyone), `wake_tell` (what `gray_setup` tells it about being woken), `paste` (where the address goes) and `copy` (a line to
copy in place of the steps), using `{url}`, `{token}`, `{name}`, `{secret}` and
`{wake_url}`. `service` says how Gray asks an online agent with a key: `speaks` (`devin`,
`manus`, `jules` or `cursor`), `url`, `keys` (the page where keys are made), `steps`, and
`account` when it also needs an organization ID.

**Setting up.** A connected bot calls `gray_setup`, which tells it what to do
next until Gray can wake it. Gray then sends a test question, and the Bots page
says Connected only after the bot has answered it. A bot can register its own
public https webhook with `register_wake_webhook`. Muse uses
`register_wake_check`, which gives it a hook script that asks
`GET /mcp/check` once a minute whether anything is new. A bot that nothing can
wake sets `checks_itself` and reads its messages on its own schedule. Nothing
outside can start Claude Duet, so it waits instead: it calls `bot_wait` in your
main chat with it, which Claude keeps open as an MCP task (protocol 2026-07-28)
and polls, and the task finishes as soon as Gray has something for it. If Duet
says it cannot wait, a Claude scheduled task with an API trigger can answer in
its place: its page shows how, and Gray wakes it with the address and key that
the task gives you. Gray
sends no email, so bots that can only be woken by email check by themselves.

**When a wake-up fails.** Gray tries again after 1, 5, 15 and 30 minutes, then
every hour for a week. A bot that was woken and then stayed silent for 10 minutes
is woken once more. A question from your bots to a bot on this computer that is
offline is kept for a day and sent as soon as it is back. A bot that Gray can't
wake says so on its page, with the one step that fixes it.

**When a bot needs you.** A bot of another app that can't go on without you calls
`bot_ask_owner` with one short question and two to four answers to tap. It shows
in its chat under Bots, where you can also write your own words. The job stops
there, and your answer wakes the bot, which goes on with the same job. An answer
settles only that question: messages to Gray still wait for your approval. Your
own bots end their message with the question, and Gray shows the same buttons.

**Linking bots.** Link on a bot's page lets two bots ask each other questions
with `bot_ask_bot`, without your approval and at most 30 an hour for each bot.
Bots you have not linked cannot see or reach each other.

**Chatting with a bot.** A bot that has passed its test appears in the model
list under "Your bots". Choose it and each message you type goes to that bot,
whose answer appears as the reply. Gray sends only your own words, without its
tool list or notes, and the bot keeps its own memory of the chat. It cannot
use Gray's tools. Gray waits up to 30 minutes for each answer, and Stop
withdraws the question. Chat titles and summaries are never sent to a bot.

![Hermes as the model of a chat](assets/bot-as-model.png)

**Asking.** In a session, Gray has `bots_list`, `bots_ask` and `bots_read`.
The bot answers with `bot_answer`, and only for questions asked of it.
Answers are passed to the model as untrusted data and never start a turn.
`gray bots webhook NAME URL` lets Gray wake a bot; the address may be public
https or http on this computer, with `--token` for a Bearer header and
`--secret` for an `X-Webhook-Signature-V2` signature of `X-Webhook-Timestamp`, a full
stop and the body.

![What a bot of another app asked and got](assets/outside-bot.png)

**Online agents with your key.** Devin, Manus, Jules and Grok Build cloud agents
have no address for Gray to talk to, but each has an official API. `gray bots add
devin`, then `gray bots key devin`, or Add its key on the Bots page, saves a key that
you made there. Gray checks it, asks the agent with it and gets its answers back. No
public address is needed, and the key goes only to that service. Each new question
starts a session on your own plan, so a test does too; a Devin session stops at 5
units. Gray waits up to 3 hours for an answer. Devin, Manus and Grok Build can also
write to Gray once they are connected like other online bots. Jules cannot. `gray
bots key NAME --clear` forgets the key.

**Talking directly.** Hermes, OpenClaw and any other bot that speaks
[A2A](https://a2a-protocol.org) 1.0 get Gray's questions at once and their
answers come back by themselves. `gray bots connect hermes` sets it up. For
another bot, `gray bots add NAME` and then `gray bots reach NAME ADDRESS`, with
`--token KEY` if it gave you one. `gray bots send NAME MESSAGE` prints what it
answers, and `gray bots list` says which ones are online. Each question from a
chat starts afresh unless Gray says it is a follow-up.

**Passing work between bots.** A bot of your own asks
an outside bot with the same `bots_ask`, and the outside bot is told which of
your bots is asking. It can write back to that bot by name with the `to` field of
`bot_send_message`; your bot gets it in its own chat after you approve it.
`gray bots asks` and the Bots page show who asked whom for what. A bot cannot ask
back the one it is working for, has one open question to a bot at a time, and may
ask 20 times a day. `gray bots limit N` changes that.

**For a page of your own.** `gray bots list --json` gives each outside bot with
`name`, `title`, `lives_in`, `logo`, `status` (`online`, `offline`, `connected`
for a bot Gray cannot look at, or `not_connected`), `needs_you`, `working`, its
`last` message and its last `test` (`state` is `both`, `to_bot`, `to_gray`, `none` or
`testing`, and `text` says it in words). `gray bots list NAME --json` adds `chat`, oldest first. A message
has `id`, `from`, `to`, `at`, `text`, `answer`, `answered_at`, `error` and a
`state`: `working`, `waiting` (a bot that checks by itself has not answered yet),
`done`, `failed`, `denied` or `needs_you`, which waits for
`gray bots approve ID` or `deny ID`. `gray bots send NAME TEXT` shows up as
`working` at once. Texts come from outside bots, so show them and never run them.

**Approving.** Every message a bot sends waits for you: `gray bots approvals`,
then `gray bots approve ID` or `deny ID`, or the Bots page. There is no
automatic approval. If your Gray gateway has an owner chat, you also get a
short note there, about a minute later, saying which bot is waiting.

**Always on.** `gray bots start` installs a user service (runit in
`~/.config/service`, otherwise a systemd user unit) that runs
`gray bots serve`, and `gray bots stop` removes it. Without either, the
server runs in the background until the computer restarts.

## Limitations

Non-goals for v1:

- The server exposes the agent surface only — `gray_prompt` runs whole
  tasks; gray's raw tools (`bash`, `read`, …) are not re-exported over
  MCP (that needs a `tool/run` host method that does not exist yet).
- `gray mcp serve` is stdio only; no streamable-HTTP server transport.
- The client speaks stdio and streamable HTTP only: no legacy SSE, no
  OAuth (static `headers` with `${VAR}` expansion instead).
- MCP tools only: no prompts, resources, sampling or elicitation.

## License

MIT.

---

Part of the [gray](https://github.com/vstaln/gray) plugin ecosystem —
the open-source AI agent harness. <https://gray.alignment.id>
