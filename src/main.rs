//! Secret santa coordinator: a zink chat bot with a secret-agent handler
//! persona. Family members add it as a contact and join by chatting; the
//! organizer runs the draw with `/dra`; everyone gets their target by DM.
//!
//! ```text
//! secret-santa --data <dir> [--relay <relay> ...] [--name <profile-name>]
//!              [--admin <pubkey-hex>] [--info <text>] [--avatar <image>]
//!              [--web-app <url>]
//! env: NEARAI_API_KEY | NEARAI_API_KEY_FILE, NEARAI_MODEL, [NEARAI_BASE_URL]
//! ```

mod handler;
mod llm;
mod state;

use std::collections::HashSet;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use zink_client::{
    Client, Contact, PresenceEvent, Reachable, Received, ResolvedName, SubjectAsk, hex, is_op_frame,
};
use zink_protocol::{PublicKey, RelayEntry};

use handler::Handler;
use llm::Llm;
use state::State;

const USAGE: &str = "usage:
  secret-santa --data <dir> [--relay <relay> ...] [--name <profile-name>]
               [--admin <pubkey-hex>] [--info <text>] [--avatar <image>]
               [--web-app <url>]

  --data    where the bot's zink key, zink state and state.json live
  --relay   home relay spec as printed by zink-relay
            (<endpoint-id>@<ip:port>#<relay-url>); needed on the first run,
            remembered after
  --name    zink profile name and the character's name (default: Agent Lussekatt)
  --admin   device key allowed to run /lista and /dra (send the bot /id to
            learn yours)
  --info    extra facts for the character to know: budget, date, ...
  --avatar  image to set as the profile avatar
  --web-app address of a zink web app; the bot then prints an invite link
            that opens it with the bot ready to add, and /inbjudan replies
            with the link

environment:
  NEARAI_API_KEY   required, unless NEARAI_API_KEY_FILE names a file holding it
  NEARAI_MODEL     required; must support tool calling
  NEARAI_BASE_URL  default https://cloud-api.near.ai/v1";

const DEFAULT_NAME: &str = "Agent Lussekatt";
const DEFAULT_BASE_URL: &str = "https://cloud-api.near.ai/v1";

struct Config {
    data: String,
    relays: Vec<String>,
    name: Option<String>,
    admin: Option<String>,
    info: Option<String>,
    avatar: Option<String>,
    web_app: Option<String>,
}

#[tokio::main]
async fn main() -> ExitCode {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn,secret_santa=info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        // No colour codes in the journal when run as a service.
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .init();
    // reqwest is built without a TLS provider of its own; see Cargo.toml.
    let _ = rustls::crypto::ring::default_provider().install_default();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), String> {
    let config = parse_args(std::env::args().skip(1))?;
    let env = |name: &str| {
        std::env::var(name)
            .ok()
            .filter(|value| !value.is_empty())
            .ok_or(format!("{name} is not set\n{USAGE}"))
    };
    let llm = Llm::new(
        &env("NEARAI_BASE_URL").unwrap_or_else(|_| DEFAULT_BASE_URL.to_string()),
        api_key(&env)?,
        env("NEARAI_MODEL")?,
    )?;

    std::fs::create_dir_all(&config.data).map_err(|e| format!("{}: {e}", config.data))?;
    let state_path = Path::new(&config.data).join("state.json");
    let state = State::load(&state_path)?;

    let (client, persona) = open_client(&config).await?;
    let client = Arc::new(client);
    let relays = client.home_relays().await;
    if let Err(error) = client.register_at_home_relays().await {
        tracing::warn!(%error, "relay registration failed; will retry on subscribe");
    }
    let invite = print_invite(&client, config.web_app.as_deref()).await?;

    // Everything that arrives feeds one queue; one worker answers in order.
    let (tx, mut rx) = mpsc::unbounded_channel::<Event>();
    {
        let (tx, healer) = (tx.clone(), client.clone());
        client.on_direct_delivery(move |messages| {
            let (tx, healer) = (tx.clone(), healer.clone());
            tokio::spawn(async move {
                healer.after_direct(&messages).await;
                let _ = tx.send(Event::Messages(messages));
            });
        });
    }
    {
        // The bot holds no contacts, so everyone's app is a stranger to it:
        // a "here" from one is how it notices someone who just added it.
        // It never states presence itself (no `set_foreground`).
        let tx = tx.clone();
        client.on_presence(move |event| {
            if let PresenceEvent::Stranger(key) = event {
                let _ = tx.send(Event::Here(key));
            }
        });
    }
    for relay in relays.clone() {
        let (tx, client) = (tx.clone(), client.clone());
        tokio::spawn(async move {
            client
                .subscribe(&relay, |messages| {
                    let _ = tx.send(Event::Messages(messages));
                })
                .await;
        });
    }
    match client.await_reachable(Duration::from_secs(15)).await {
        Reachable::ByKey => tracing::info!("online: reachable by key"),
        other => tracing::warn!(?other, "not dialable by key; mailboxes still work"),
    }

    let mut bot = Bot {
        handler: Handler::new(
            state,
            state_path,
            llm,
            persona,
            config.admin,
            config.info,
            invite,
        ),
        me: client.public_key(),
        client,
        fallback_relays: relays,
        asked: HashSet::new(),
        seen: HashSet::new(),
        welcomed: HashSet::new(),
    };
    // A draw whose messages didn't all go out before a restart.
    bot.send_briefings().await;
    while let Some(event) = rx.recv().await {
        match event {
            Event::Messages(batch) => {
                for message in batch {
                    bot.on_message(message).await;
                }
            }
            Event::Here(key) => bot.on_here(key).await,
        }
    }
    Ok(())
}

/// The key from `NEARAI_API_KEY`, or from the file `NEARAI_API_KEY_FILE`
/// names (how a systemd credential or an agenix secret is handed over).
fn api_key(env: &impl Fn(&str) -> Result<String, String>) -> Result<String, String> {
    match env("NEARAI_API_KEY_FILE") {
        Ok(path) => {
            let key = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
            Ok(key.trim().to_string())
        }
        Err(_) => env("NEARAI_API_KEY"),
    }
}

enum Event {
    Messages(Vec<Received>),
    /// A key that is no contact of ours said it is online.
    Here(PublicKey),
}

struct Bot {
    handler: Handler,
    client: Arc<Client>,
    me: PublicKey,
    /// Where to deposit for someone whose own relays can't be learned.
    fallback_relays: Vec<RelayEntry>,
    /// Keys already asked for their record this run.
    asked: HashSet<PublicKey>,
    /// Envelope ids already handled (the same message can arrive twice).
    seen: HashSet<[u8; 32]>,
    /// Keys a welcome was attempted for this run. Everyone's app pings
    /// twice a minute; one attempt per run is enough.
    welcomed: HashSet<PublicKey>,
}

impl Bot {
    async fn on_message(&mut self, message: Received) {
        let sender = message.envelope.core.sender;
        if sender == self.me || !self.seen.insert(message.envelope.id().0) {
            return;
        }
        let Ok(body) = &message.body else {
            return;
        };
        if is_op_frame(body) {
            return;
        }
        let text = String::from_utf8_lossy(body);
        if text.trim().is_empty() {
            return;
        }
        let from = hex::encode(&sender.0);
        tracing::info!(from = &from[..8], "message");
        // Someone new: look up the name they gave zink, so the handler
        // doesn't have to ask for it a second time.
        let profile = if self.handler.wants_profile(&from) {
            self.profile_name(sender).await
        } else {
            None
        };
        let reply = self.handler.handle(&from, &text, profile).await;
        if let Err(error) = self.send(sender, &reply).await {
            tracing::error!(to = &from[..8], %error, "reply not sent");
        }
        for outgoing in self.handler.take_outbox() {
            let Ok(bytes) = hex::parse32(&outgoing.to) else {
                tracing::error!(key = outgoing.to, "state holds a malformed key");
                continue;
            };
            match self.send(PublicKey(bytes), &outgoing.text).await {
                Ok(()) => {
                    self.handler.mark_relayed(&outgoing);
                    tracing::info!(to = &outgoing.to[..8], "greeting passed on");
                }
                Err(error) => {
                    tracing::error!(to = &outgoing.to[..8], %error, "greeting not sent")
                }
            }
        }
        self.send_briefings().await;
    }

    /// Someone's app said "here". If the handler has never talked to them
    /// and joining is open, they have just added the bot: write first.
    async fn on_here(&mut self, key: PublicKey) {
        let from = hex::encode(&key.0);
        if !self.handler.wants_profile(&from) || !self.welcomed.insert(key) {
            return;
        }
        tracing::info!(from = &from[..8], "newcomer online");
        let profile = self.profile_name(key).await;
        let Some(welcome) = self.handler.welcome(&from, profile).await else {
            return;
        };
        if let Err(error) = self.send(key, &welcome).await {
            tracing::error!(to = &from[..8], %error, "welcome not sent");
        }
    }

    /// Send every mission message the draw still owes.
    async fn send_briefings(&mut self) {
        for key in self.handler.state.unbriefed() {
            let Ok(bytes) = hex::parse32(&key) else {
                tracing::error!(key, "state holds a malformed key");
                continue;
            };
            let Some(text) = self.handler.briefing(&key).await else {
                continue;
            };
            match self.send(PublicKey(bytes), &text).await {
                Ok(()) => {
                    self.handler.mark_briefed(&key, &text);
                    tracing::info!(to = &key[..8], "briefing sent");
                }
                Err(error) => {
                    tracing::error!(to = &key[..8], %error, "briefing not sent; retried on restart")
                }
            }
        }
    }

    /// DM `to` alone — always sealed to that one key, whatever conversation
    /// they wrote in. `Ok` once the message is in zink's outbox: delivery
    /// that fails now is retried by zink.
    async fn send(&mut self, to: PublicKey, text: &str) -> Result<(), String> {
        let contact = Contact {
            keys: vec![to],
            relays: self.route_to(to).await,
        };
        let staged = self
            .client
            .stage_send(&[contact], text.as_bytes().to_vec(), vec![])
            .await?;
        if let Err(error) = self.client.deliver(&staged).await {
            tracing::warn!(%error, "delivery failed; queued in the outbox");
        }
        Ok(())
    }

    /// Ask a key we hold nothing about for its record: once per run, and
    /// only answered while they are online. It carries their relays and
    /// the name on their profile.
    async fn learn(&mut self, key: PublicKey) {
        if self.client.relay_resolution(key).await.is_none() && self.asked.insert(key) {
            let outcome = self.client.ask_subject(key).await;
            tracing::info!(
                key = &hex::encode(&key.0)[..8],
                answered = matches!(outcome, SubjectAsk::Answered),
                "asked sender for their record"
            );
        }
    }

    /// The name on a sender's own zink profile, if they have served it.
    async fn profile_name(&mut self, key: PublicKey) -> Option<String> {
        self.learn(key).await;
        match self.client.resolve_name(key).await {
            Ok(ResolvedName::Learned(names)) => names
                .into_iter()
                .find(|name| name.confirmed_by_subject)
                .map(|name| name.name),
            _ => None,
        }
    }

    /// Mailbox relays for a key. People write to the bot without the bot
    /// holding their record, so: what zink already knows, else ask them for
    /// their record (once per run), else assume they share our relay.
    async fn route_to(&mut self, key: PublicKey) -> Vec<RelayEntry> {
        self.learn(key).await;
        match self.client.relay_resolution(key).await {
            Some(resolution) if !resolution.relays.is_empty() => resolution.relays,
            _ => self.fallback_relays.clone(),
        }
    }
}

/// Open the zink client, creating the key and profile on first run. Returns
/// it with the profile name in effect.
async fn open_client(config: &Config) -> Result<(Client, String), String> {
    let key_path = Path::new(&config.data)
        .join("agent.key")
        .to_string_lossy()
        .into_owned();
    let client = Client::open_or_create(&key_path).await?;
    let stored_name = client.profile_name().await;
    let stored_relays = client.home_relay_specs().await;
    let name = config
        .name
        .clone()
        .or(stored_name.clone())
        .unwrap_or_else(|| DEFAULT_NAME.to_string());
    let relays = if config.relays.is_empty() {
        stored_relays.clone()
    } else {
        config.relays.clone()
    };
    if relays.is_empty() {
        return Err(format!("no home relay yet: pass --relay\n{USAGE}"));
    }
    let mut client = client;
    if stored_name.as_deref() != Some(name.as_str()) || stored_relays != relays {
        client.set_profile(&name, &relays).await?;
        tracing::info!(name, ?relays, "profile updated");
        // The endpoint homes to the profile's relays at open; reopen so a
        // changed profile takes effect.
        client.close().await;
        client = Client::open(&key_path).await?;
    }
    if let Some(path) = &config.avatar {
        let image = std::fs::read(path).map_err(|e| format!("read {path}: {e}"))?;
        client.set_avatar(image).await?;
    }
    Ok((client, name))
}

/// Print what the family scans or pastes to add the bot.
/// Print what people add the bot by. Returns the invite link, if a web app
/// was named: the bot's code in the fragment of the app's address, which
/// the app picks up on opening (zink's `app/ui/src/invite.rs`).
async fn print_invite(client: &Client, web_app: Option<&str>) -> Result<Option<String>, String> {
    let payload = client.my_record().await?.to_qr_string();
    println!("bot key: {}", hex::encode(&client.public_key().0));
    println!("{payload}");
    // The code is base32, so it needs no escaping in a fragment.
    let link = web_app.map(|app| format!("{}/#{payload}", app.trim_end_matches('/')));
    if let Some(link) = &link {
        println!("invite link: {link}");
    }
    if let Ok(code) = qrcode::QrCode::new(payload.as_bytes()) {
        println!(
            "{}",
            code.render::<qrcode::render::unicode::Dense1x2>().build()
        );
    }
    Ok(link)
}

fn parse_args(args: impl Iterator<Item = String>) -> Result<Config, String> {
    let mut config = Config {
        data: String::new(),
        relays: Vec::new(),
        name: None,
        admin: None,
        info: None,
        avatar: None,
        web_app: None,
    };
    let mut args = args;
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next()
                .ok_or(format!("missing value for {flag}\n{USAGE}"))
        };
        match flag.as_str() {
            "--data" => config.data = value()?,
            "--relay" => config.relays.push(value()?),
            "--name" => config.name = Some(value()?),
            "--admin" => {
                let key = value()?.to_lowercase();
                hex::parse32(&key).map_err(|_| "--admin: expected a 64-char hex key")?;
                config.admin = Some(key);
            }
            "--info" => config.info = Some(value()?),
            "--avatar" => config.avatar = Some(value()?),
            "--web-app" => config.web_app = Some(value()?),
            _ => return Err(USAGE.to_string()),
        }
    }
    if config.data.is_empty() {
        return Err(format!("missing --data\n{USAGE}"));
    }
    Ok(config)
}
