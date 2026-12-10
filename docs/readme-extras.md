# Additional sections (moved from README)

## Headless mode and control channel

`herdr-talk serve` runs the chat without a screen, for a GUI or another local program. It has no keys: it ends on a termination signal (a Ctrl+C in the terminal sends one) or on a `shutdown` request.

`run` and `serve` both open a local control channel: a TCP port on `127.0.0.1`, protected by a per-run token. The port and token are written to `control-<pid>.json` in the state folder (readable only by your user) and removed when the chat ends. The commands are `lines`, `peers` and `send`; `serve` also accepts `shutdown`. See [configuration](configuration.md#control-channel).

## Windows GUI

`gui/` is a separate Windows app (Rust, eframe) that shows the chat in its own window. It first tries to start `herdr-talk serve` hidden and connect to it; if that fails, it runs the chat inside the window (embedded mode). A start screen with an enter button comes first. Each window is its own chat node. The top bar has a theme select (Dark, Light, Amber, Green) and a CRT checkbox (on by default: scanlines and a bezel). The text uses the Galmuri11 font (`gui/assets`, SIL OFL). See the [usage guide](usage.md#11-windows-gui).

```sh
cd gui
cargo run --release
```

## Connection mode: Local or Supabase

- **Local (LAN)**: the default. UDP broadcast discovers peers. A LAN chat holds up to 10 people, this PC included.
- **Supabase**: a many-participant room relay. The server generates a random 8-character room ID when **Create room** is used; share it so others can join. **Retired:** the peer-ID-based one-to-one relay.
- Room IDs are 8-character `A-Z0-9` values; input ignores case, spaces and dashes. Legacy peer IDs remain only for signed peer-row publishing, not as a room-join input. Trust codes are also 8 characters, but the SAS commit design is decided and implementation is pending.
- Rooms expire 24 hours after creation and cannot be extended; expired joins return `410`. Expiry cleanup is implemented but not deployed.
- **Deployment blocker:** room RLS is publicly open and create/join requests have no signature verification. Resolve both before deployment.

See [Supabase relay](supabase-relay.md) for the current model and unverified items.

## Host (방장)

The first node started on a PC is the **host** (named "Host" unless `--name` is given, with a `[Host]` badge). It holds the host lock (`phone.lock`) for this PC, and the next node takes over when the host exits. In Supabase mode the `[host]` badge means the room's creator instead.

## Names

If another peer already uses your name, the node with the larger id adds a number (`Liam` becomes `Liam2`, then `Liam3`). Only peers whose key matches their id are considered, and an automatic rename happens at most once every 60 seconds. See [usage](usage.md#6-names).

## Language

Chat text follows the PC's language: English, Korean, Russian, French, Spanish, German, or Japanese, otherwise English. Set `HERDR_TALK_LANG` or `"lang"` in `config.json` to override it. See [configuration](configuration.md#language).

