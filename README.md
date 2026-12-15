# Secret santa 2026: Operation Julklapp

A [zink](../zink) chat bot that coordinates the family's secret santa. It plays
a secret-agent handler ("Agent Lussekatt", in Swedish or English). Family members add it
as a contact and join by chatting; the organizer runs the draw; everyone gets
their target by DM.

## Run

```sh
export NEARAI_API_KEY=...      # or NEARAI_API_KEY_FILE=/path/to/file-holding-the-key
export NEARAI_MODEL=...        # any id from https://cloud-api.near.ai/v1/models with tool calling
nix run . -- \
  --data ./data \
  --relay '<endpoint-id>@<ip:port>#<relay-url>' \
  --admin <your-device-key-hex> \
  --info 'Budget 300 kr. Utdelning på julafton.'
```

`nix develop` gives a shell with cargo, clippy and rustfmt. zink is a git
dependency pinned in `Cargo.toml`.

- `--relay` is only needed on the first run; the profile is remembered in `--data`.
- On start it prints its `ZINK:` record and a QR code. That is what people scan to add it.
- `--admin`: send the bot `/id` from your own device to get your key, then restart with it.
- `--web-app https://…` names a zink web app. The bot then also prints an invite link
  (`<web-app>/#ZINK:…`) that opens the app with the bot ready to add.
- `--name` changes the profile and character name, `--avatar <image>` sets a profile picture.

## Using it

Everyone chats with the bot in a DM. The bot writes first: when someone who
has just added it opens the app, their app says "here" (zink presence), and
the bot welcomes them. It looks up the name on their zink profile and
registers them under it if it looks like a first name; otherwise (or if their
device can't be reached to ask) it asks for their real first name. Someone
with presence turned off gets the same treatment on their first message. Until the draw they can change name or leave by asking.

Commands (plain code, not the LLM):

| Command   | Who   | What |
|-----------|-------|------|
| `/id`     | anyone | Replies with your device key. |
| `/inbjudan` | anyone | Replies with the invite link (needs `--web-app`). |
| `/lista`  | admin | Who has joined. |
| `/dra`    | admin | Shows the roster and asks for confirmation. |
| `/dra ja` | admin | Runs the draw and sends everyone their target. Once only. |

The draw shuffles everyone who joined and gives each person the next one in
the list. After it, joining and leaving are closed, and anyone can ask the bot
to repeat their own target.

### Files

Everyone has a file with the bot: gift-relevant things they have said about
themselves (wishes, dislikes, sizes). The bot adds to it when such things come
up, tells the person it did, and lets them hear or remove entries. Their
secret santa can ask the bot about it and gets hints in character, or the
plain text on request. This works before the draw too. Nothing else from a
chat is shared, and a file is only visible to its owner and their santa.

### Greetings

After the draw, anyone who is in can ask the bot to pass a message to their
target ("fråga vad hen önskar sig") or to their own secret santa (to answer).
The bot rewords it in its own voice and delivers it as a DM.

- It sends nothing without a yes. It first says what it will pass on and to
  whom, and only the person's very next message can confirm it. Code enforces
  this, not the prompt: a send without a proposal from the previous turn fails.
- A message to a target is refused if it contains the sender's name. Everything
  else that could give the sender away (shared memories, "your brother") is up
  to the prompt and the sender.
- Who gives to whom is looked up in code. The recipient's conversation never
  contains the sender's identity.

### Languages

The bot answers in Swedish or English, whichever the person last wrote in
(a word count in `state.rs`, stored per person; Swedish until it can tell).
The mission message goes out in that language too. A greeting between two
people who use different languages is translated on delivery, outside the
sender's chat: the sender's side never learns what language the other end
speaks, since that alone could give a secret santa away.

## State

`data/state.json` holds everything: who joined, the assignments, and recent
chat turns per person. It is plain text, so reading it spoils the surprise.
To start over, stop the bot and delete it. `data/agent.key` and
`data/agent.key.state/` are the bot's zink identity and store; keep them, or
everyone has to add the bot again.

## Limits

- One device per person: someone who writes from a second device is a second person to the bot.
- Replies always go to the sender alone, so adding the bot to a group chat gets you a DM back.
- If the bot can't learn a sender's relay, it deposits the reply on its own home relay.
