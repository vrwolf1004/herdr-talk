//! Network side. One JSON object per UDP packet. One TCP connection carries one message:
//! - encrypted (default): a Noise IK handshake, then one encrypted JSON object. Only for verified peers.
//! - plain (only with "plaintext": true): one JSON object, as the Python 0.5.x versions sent it.
//!   Never used for a peer that has a key.

use crate::chat::{default_name, Chat, Line, Me, Peer, MAX_PEERS, MAX_TEXT_CHARS, MAX_TOTAL_PEERS};
use crate::i18n::t;
use crate::store::{self, Identity};
use crate::text::{clean_text, peer_name, plain_sender, sender_name, squeeze_spaces};
use serde_json::{json, Value};
use socket2::{Domain, Protocol, Socket, Type};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::path::Path;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const APP: &str = "herdr-talk";
pub const DEFAULT_UDP_PORT: u16 = 47850; // discovery port, the same on every PC
/// Environment variable for the discovery port. Only for separate test networks: unset means the default.
pub const UDP_PORT_VARIABLE: &str = "HERDR_TALK_UDP_PORT";

/// The discovery port: HERDR_TALK_UDP_PORT when it is set and not empty, else DEFAULT_UDP_PORT.
/// A value that is not a port number (1–65535) is an error, never a silent fallback.
pub fn udp_port() -> Result<u16, String> {
    parse_udp_port(std::env::var(UDP_PORT_VARIABLE).ok().as_deref())
}

fn parse_udp_port(value: Option<&str>) -> Result<u16, String> {
    match value.map(str::trim) {
        None | Some("") => Ok(DEFAULT_UDP_PORT),
        Some(text) => Some(text).filter(|digits| !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|digits| digits.parse::<u16>().ok()).filter(|port| *port != 0)
            .ok_or_else(|| format!("{UDP_PORT_VARIABLE} must be a port number from 1 to 65535, got {text:?}")),
    }
}
const ANNOUNCE_INTERVAL: Duration = Duration::from_secs(2);
const MAX_MESSAGE_BYTES: usize = 64 * 1024;
const MAX_FRAME: usize = u16::MAX as usize; // a Noise frame carries a 2-byte length
const NOISE_PATTERN: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";
const SEND_TIMEOUT: Duration = Duration::from_secs(3);
/// Total time for one incoming connection: its first byte, the handshake and the message. Not per read.
const CONNECTION_TIME: Duration = Duration::from_secs(3);
/// Incoming connections handled at once, all addresses together. Each one beyond this is closed unread.
const MAX_CONNECTIONS: usize = 16;
/// Incoming connections handled at once from one address. Each one beyond this is closed unread.
const MAX_PER_IP: usize = 3;
const LOOP_POLL: Duration = Duration::from_millis(500); // how often loops check for the stop signal
const ACCEPT_POLL: Duration = Duration::from_millis(50);

/// Bind the sockets, then discover peers and receive messages in the background.
/// Keys and trusted peers live in the state folder; plain messages follow config.json.
pub fn start(name: Option<String>, tcp_port: u16, udp_port: u16) -> io::Result<Arc<Chat>> {
    start_in(name, tcp_port, udp_port, &store::state_dir(), store::plaintext_allowed())
}

/// start with the state folder and the plain-message choice given.
pub fn start_in(name: Option<String>, tcp_port: u16, udp_port: u16, state: &Path, plaintext: bool) -> io::Result<Arc<Chat>> {
    let server = TcpListener::bind(("0.0.0.0", tcp_port))?;
    server.set_nonblocking(true)?;
    let listener = discovery_socket(udp_port)?;
    let identity = match store::read_identity(state)? {
        Some(identity) => identity,
        None => {
            let keys = noise_builder().generate_keypair().map_err(noise_error)?;
            let identity = Identity { public: keys.public, secret: keys.private };
            store::write_identity(state, &identity)?;
            identity
        }
    };
    let me = Me {
        id: store::peer_id(&identity.public),
        name: name.unwrap_or_else(default_name),
        port: server.local_addr()?.port(),
        key: identity.public,
        secret: identity.secret,
    };
    let mut chat = Chat::new(me);
    chat.trusted = Mutex::new(store::read_trusted(state)?);
    chat.plaintext = plaintext;
    chat.state_dir = Some(state.to_path_buf());
    let chat = Arc::new(chat);
    // The first node on this PC is the host (방장): the badge shows it; the name stays a country name, as on every node.
    chat.try_become_host();
    let (receiver, announcer, peers) = (chat.clone(), chat.clone(), chat.clone());
    thread::spawn(move || receive_messages(server, receiver));
    thread::spawn(move || announce(udp_port, announcer));
    thread::spawn(move || listen_for_peers(listener, peers));
    Ok(chat)
}

/// Several chats on one PC share the discovery port, so the address is reusable.
fn discovery_socket(udp_port: u16) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    socket.bind(&SocketAddr::from(([0, 0, 0, 0], udp_port)).into())?;
    socket.set_read_timeout(Some(LOOP_POLL))?;
    Ok(socket.into())
}

/// Broadcast this instance's name, port and key every few seconds.
fn announce(udp_port: u16, chat: Arc<Chat>) {
    let Ok(socket) = UdpSocket::bind(("0.0.0.0", 0)) else { return };
    if socket.set_broadcast(true).is_err() {
        return;
    }
    chat.stop.wait(NAME_SETTLE);
    chat.resolve_name_conflict();
    while !chat.stop.is_set() {
        let me = chat.me.lock().unwrap().clone();
        let payload = announce_payload(&chat, &me);
        let _ = socket.send_to(payload.as_bytes(), ("255.255.255.255", udp_port));
        chat.stop.wait(ANNOUNCE_INTERVAL);
    }
}

/// Errors in a row before a receive loop gives up. Each one waits LOOP_POLL, so a broken socket does not spin.
const LOOP_ERRORS: u32 = 50;

/// One error in a receive loop. False when the loop must end: after LOOP_ERRORS in a row, with one notice in the chat.
fn keep_receiving(chat: &Chat, failures: &mut u32) -> bool {
    *failures += 1;
    if *failures < LOOP_ERRORS {
        chat.stop.wait(LOOP_POLL);
        return true;
    }
    chat.say(t("net.receive_stopped", &[]));
    false
}

/// Remember every other instance that announces itself.
fn listen_for_peers(socket: UdpSocket, chat: Arc<Chat>) {
    let mut buffer = [0; 4096];
    let mut failures = 0;
    while !chat.stop.is_set() {
        match socket.recv_from(&mut buffer) {
            Ok((size, address)) => {
                failures = 0;
                remember_peer(&chat, &buffer[..size], address.ip().to_string());
                // The reveal workers need the Arc, so they are started here, not inside the parser.
                for (key, ip, port) in chat.take_reveal_requests() {
                    reveal_later(&chat, &key, &ip, port);
                }
            }
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            // A transient error (a datagram too big for the buffer, a reset) is skipped; the socket stays open.
            Err(_) => {
                if !keep_receiving(&chat, &mut failures) {
                    return;
                }
            }
        }
    }
}

/// The discovery packet: name, port, key, and one commitment per known peer (the commitment this PC makes for that peer).
fn announce_payload(chat: &Chat, me: &Me) -> String {
    // Always sent, empty when no peer is known yet: a missing key means an old version, not a first contact.
    let commits = chat.announced_commits().into_iter().map(|(key, commit)| (key, Value::String(commit))).collect();
    json!({"app": APP, "id": me.id, "name": me.name, "port": me.port, "key": store::to_hex(&me.key), "commits": Value::Object(commits)}).to_string()
}

/// How long a new chat listens for announcements before it announces itself, so a name that clashes with a
/// peer already there is settled first. Peers announce every ANNOUNCE_INTERVAL, so this covers one round.
const NAME_SETTLE: Duration = Duration::from_millis(2100);

fn remember_peer(chat: &Chat, data: &[u8], ip: String) {
    remember_peer_inner(chat, data, ip);
    chat.resolve_name_conflict();
}

fn remember_peer_inner(chat: &Chat, data: &[u8], ip: String) {
    // CLOUD SERVICE has no LAN chat, and the first-run screen has not chosen yet: no LAN peer is remembered, asked to be
    // verified (/join) or kicked.
    if chat.is_supabase() || !chat.is_lan_listening() {
        return;
    }
    let Ok(info) = serde_json::from_slice::<Value>(data) else { return };
    let id = info.get("id").and_then(Value::as_str).unwrap_or("");
    let port = info.get("port").and_then(Value::as_u64).and_then(|port| u16::try_from(port).ok()).unwrap_or(0);
    let me = chat.me.lock().unwrap().clone();
    // Another chat on this PC has our id and key, but another port.
    if info.get("app").and_then(Value::as_str) != Some(APP) || (id == me.id && port == me.port) {
        return;
    }
    let key = match info.get("key").and_then(Value::as_str) {
        Some(text) => match store::from_hex(text) {
            Some(key) if key.len() == 32 && store::peer_id(&key) == id => Some(key),
            _ => return, // a key that does not hash to the id is forged
        },
        // A key-derived id without its key is a peer stripping its key to force plain text.
        None if id.len() == 64 => return,
        None => None,
    };
    // This PC's own key belongs to another pane here. Only an announcement from a local address is taken.
    if key.as_deref() == Some(me.key.as_slice()) && !is_local_address(&ip) {
        return;
    }
    // The commitment (SAS): the one this peer gave us for us. Pinned at first sight; a different one is refused.
    // Without one the peer is an old version and cannot be verified.
    let commit: Option<[u8; 32]> = match key.as_deref() {
        Some(_) => info.get("commits").and_then(Value::as_object).and_then(|map| map.get(&store::to_hex(&me.key))).and_then(Value::as_str).and_then(store::from_hex).and_then(|bytes| bytes.try_into().ok()),
        None => None,
    };
    if let (Some(key), Some(commit)) = (key.as_deref(), commit) {
        if !chat.pin_commit(key, commit) {
            if chat.refuse_once(key, commit) {
                chat.say(t("peer.key_changed", &[("name", &peer_name(info.get("name").and_then(Value::as_str))), ("ip", &ip)]));
            }
            return;
        }
    }
    if let Some(key) = key.as_deref() {
        chat.my_nonce_for(key); // our nonce for this peer; its commitment goes out in the next announce
    }
    // A key the user trusts: an announcement may not rename its entry or move it to another address.
    let trusted = key.as_deref().is_some_and(|key| chat.trusts(key));
    let name = key.as_deref().and_then(|key| chat.trusted_name(key)).unwrap_or_else(|| peer_name(info.get("name").and_then(Value::as_str)));
    // A key kicked for not joining in time stays out for this chat. Otherwise its join clock starts with this announce.
    if let Some(key) = key.as_deref() {
        if chat.is_kicked(key, &name, &ip) {
            return;
        }
        chat.note_waiting(key);
    }
    // A room holds MAX_PEERS with this PC. Only verified (trusted) peers count: a new peer is ignored while MAX_PEERS - 1
    // of them are here. Known peers always pass.
    let here = chat.fresh_peers();
    let is_known = here.iter().any(|known| known.id == id);
    let verified = |known: &Peer| known.key.as_deref().is_some_and(|key| chat.trusts(key));
    if !is_known && here.iter().filter(|known| verified(known)).count() >= MAX_PEERS - 1 {
        return;
    }
    // Unverified and keyless peers have their own cap of MAX_TOTAL_PEERS: when it is full, the one quietest for longest makes room.
    // Trusted peers are never held back by it.
    let trusted_new = key.as_deref().is_some_and(|key| chat.trusts(key));
    if !is_known && !trusted_new {
        let unverified: Vec<&Peer> = here.iter().filter(|known| !verified(known)).collect();
        if unverified.len() >= MAX_TOTAL_PEERS {
            if let Some(oldest) = unverified.iter().min_by_key(|known| known.seen) {
                let (oid, oport, oip) = (oldest.id.clone(), oldest.port, oldest.ip.clone());
                chat.peers.lock().unwrap().retain(|known| !(known.id == oid && known.port == oport && known.ip == oip));
            }
        }
    }
    let peer = Peer { id: id.to_string(), name: name.clone(), ip: ip.clone(), port, seen: Instant::now(), key: key.clone() };
    let mut peers = chat.peers.lock().unwrap();
    if trusted {
        // Only refreshes an entry at the same address. A new address adds an entry; the old one stays as it was.
        // Another pane on this PC (own key, local address) may rename itself, since its key is ours.
        if let Some(known) = peers.iter_mut().find(|known| known.id == id && known.port == port && known.ip == ip) {
            known.seen = Instant::now();
            if key.as_deref() == Some(me.key.as_slice()) {
                known.name = name;
            }
            return;
        }
    } else if let Some(known) = peers.iter_mut().find(|known| known.id == id && known.port == port) {
        *known = peer;
        return;
    }
    peers.push(peer);
    drop(peers);
    chat.say(t("peer.joined", &[("name", &name), ("ip", &ip)]));
    if let Some(key) = key.filter(|key| !chat.trusts(key)) {
        // A new key from an address we trusted before is a changed key, not a new peer, unless the trusted key is
        // still announcing from that address: then this is another identity on the same PC.
        let alive = chat.fresh_peers();
        let changed = chat.trusted.lock().unwrap().iter().any(|trusted| {
            trusted.ip == ip && !alive.iter().any(|peer| peer.ip == ip && peer.key.as_deref() == Some(trusted.key.as_slice()))
        });
        if changed {
            chat.say(t("peer.key_changed", &[("name", &name), ("ip", &ip)]));
        } else if commit.is_some() {
            // The code is shown only after both nonces are known (see reveal_later), never from the announce alone.
            chat.request_reveal(&key, &ip, port);
        } else if info.get("commits").is_none() {
            chat.say(t("net.old_version", &[("name", &name), ("ip", &ip)]));
        }
        // Commits present but not for us yet (first contact): the next announce carries ours, so say nothing.
    }
}

/// Accept TCP connections. Each connection carries one message.
fn receive_messages(server: TcpListener, chat: Arc<Chat>) {
    let open = Arc::new(Mutex::new(Open::default()));
    let mut failures = 0;
    while !chat.stop.is_set() {
        match server.accept() {
            Ok((conn, address)) => {
                failures = 0;
                let ip = address.ip().to_string();
                // Connections from unknown addresses or over the rate limit are closed unread.
                if !chat.admit_sender(&ip) {
                    continue;
                }
                // Too many open connections, from this address or in all: close this one unread.
                let Some(slot) = Slot::take(&open, &ip) else { continue };
                let chat = chat.clone();
                thread::spawn(move || {
                    let _slot = slot; // given back when this thread ends
                    if let Ok(conn) = Deadline::new(conn, CONNECTION_TIME) {
                        receive_one(conn, &chat);
                    }
                });
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => chat.stop.wait(ACCEPT_POLL),
            Err(_) => {
                if !keep_receiving(&chat, &mut failures) {
                    return;
                }
            }
        }
    }
}

/// Open incoming connections, in all and per address.
#[derive(Default)]
struct Open {
    total: usize,
    per_ip: HashMap<String, usize>,
}

/// One open incoming connection. Given back when dropped.
struct Slot {
    open: Arc<Mutex<Open>>,
    ip: String,
}

impl Slot {
    fn take(open: &Arc<Mutex<Open>>, ip: &str) -> Option<Slot> {
        let mut counts = open.lock().unwrap();
        let from_ip = counts.per_ip.get(ip).copied().unwrap_or(0);
        if counts.total >= MAX_CONNECTIONS || from_ip >= MAX_PER_IP {
            return None;
        }
        counts.total += 1;
        counts.per_ip.insert(ip.to_string(), from_ip + 1);
        Some(Slot { open: open.clone(), ip: ip.to_string() })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut counts = self.open.lock().unwrap();
        counts.total -= 1;
        let left = counts.per_ip.get(&self.ip).copied().unwrap_or(1) - 1;
        if left == 0 {
            counts.per_ip.remove(&self.ip);
        } else {
            counts.per_ip.insert(self.ip.clone(), left);
        }
    }
}

/// A TCP connection that must finish within its time in total. Each read or write gets only the time left,
/// so a peer that drips bytes slowly cannot hold the thread.
struct Deadline {
    stream: TcpStream,
    until: Instant,
}

impl Deadline {
    fn new(stream: TcpStream, time: Duration) -> io::Result<Self> {
        stream.set_nonblocking(false)?;
        Ok(Deadline { stream, until: Instant::now() + time })
    }

    fn arm(&self) -> io::Result<()> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(ErrorKind::TimedOut, "connection took too long"));
        }
        self.stream.set_read_timeout(Some(left))?;
        self.stream.set_write_timeout(Some(left))
    }
}

impl Read for Deadline {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.arm()?;
        self.stream.read(buf)
    }
}

impl Write for Deadline {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.arm()?;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

/// A plain message starts with '{'. Anything else is a Noise handshake.
fn receive_one(mut conn: impl Read + Write, chat: &Chat) {
    let mut first = [0; 1];
    if conn.read_exact(&mut first).is_err() {
        return;
    }
    let received = if first[0] == b'{' {
        if !chat.plaintext {
            return;
        }
        read_plain(&mut conn, first[0]).ok().map(|data| (data, None))
    } else {
        match receive_encrypted(&mut conn, first[0], chat) {
            Ok(Some((data, key))) => Some((data, Some(key))),
            // A reveal was exchanged on this connection: nothing to show.
            Ok(None) | Err(_) => None,
        }
    };
    if let Some((data, key)) = received {
        deliver(&data, key.as_deref(), chat);
    }
}

fn read_plain(conn: &mut impl Read, first: u8) -> io::Result<Vec<u8>> {
    let mut data = vec![first];
    let mut chunk = [0; 4096];
    while data.len() <= MAX_MESSAGE_BYTES {
        match conn.read(&mut chunk)? {
            0 => break,
            size => data.extend_from_slice(&chunk[..size]),
        }
    }
    if data.len() > MAX_MESSAGE_BYTES {
        return Err(io::Error::new(ErrorKind::InvalidData, "message too large"));
    }
    Ok(data)
}

/// Noise IK responder. The handshake shows the sender's key before we answer, so an unverified
/// sender gets no answer at all. Returns the message and the verified key.
fn receive_encrypted(conn: &mut (impl Read + Write), first: u8, chat: &Chat) -> io::Result<Option<(Vec<u8>, Vec<u8>)>> {
    let mut second = [0; 1];
    conn.read_exact(&mut second)?;
    let hello = read_body(conn, usize::from(u16::from_be_bytes([first, second[0]])))?;
    let secret = chat.me.lock().unwrap().secret.clone();
    let mut handshake = noise_builder().local_private_key(&secret).map_err(noise_error)?.build_responder().map_err(noise_error)?;
    let mut buffer = vec![0; MAX_FRAME];
    handshake.read_message(&hello, &mut buffer).map_err(noise_error)?;
    let sender = handshake.get_remote_static().map(<[u8]>::to_vec).ok_or_else(|| invalid("no sender key"))?;
    let trusted = chat.trusts(&sender);
    // A peer not verified yet may only reveal its nonce, and only when it announced a commitment. Nothing else is answered.
    if !trusted && chat.commit_of(&sender).is_none() {
        return Err(invalid("sender is not verified"));
    }
    let n = handshake.write_message(&[], &mut buffer).map_err(noise_error)?;
    write_frame(conn, &buffer[..n])?;
    let mut session = handshake.into_transport_mode().map_err(noise_error)?;
    let frame = read_frame(conn)?;
    let n = session.read_message(&frame, &mut buffer).map_err(noise_error)?;
    let payload = buffer[..n].to_vec();
    if trusted {
        return Ok(Some((payload, sender)));
    }
    let nonce = read_reveal(chat, &sender, &payload)?;
    if chat.reveal_of(&sender).is_some_and(|known| known != nonce) {
        // A second, different reveal from the same peer: refuse the connection, with one line of warning (as Python does).
        let (name, _ip) = chat.peer_by_key(&sender).unwrap_or_else(|| ("?".to_string(), "?".to_string()));
        chat.say(t("net.other_reveal", &[("name", &name)]));
        return Err(invalid("a different reveal from this peer was already given"));
    }
    if chat.set_reveal(&sender, nonce) {
        show_code(chat, &sender);
    }
    // Our reveal (our nonce for this peer) goes back on the same connection, so the initiator gets it too.
    let n = session.write_message(reveal_message(chat, &sender).as_bytes(), &mut buffer).map_err(noise_error)?;
    write_frame(conn, &buffer[..n])?;
    Ok(None)
}

/// How often a peer's reveal is tried. A known peer's announce does not ask for it again, so the worker keeps trying
/// while the peer is still announcing (fresh); it stops then, or when the code is known.
const REVEAL_RETRY: Duration = Duration::from_secs(2);

/// Fetch a peer's reveal in the background, then show its code. One worker per peer; it stops when the code is known.
fn reveal_later(chat: &Arc<Chat>, key: &[u8], ip: &str, port: u16) {
    if !chat.start_reveal(key) {
        return;
    }
    let (chat, key, ip) = (chat.clone(), key.to_vec(), ip.to_string());
    thread::spawn(move || {
        loop {
            let announcing = chat.fresh_peers().iter().any(|peer| peer.key.as_deref() == Some(key.as_slice()));
            if chat.stop.is_set() || chat.sas_for(&key).is_some() || !announcing {
                break;
            }
            match exchange_reveal(&chat, &ip, port, &key) {
                Ok(nonce) => {
                    if chat.set_reveal(&key, nonce) {
                        show_code(&chat, &key);
                    }
                    break;
                }
                Err(_) => chat.stop.wait(REVEAL_RETRY),
            }
        }
        chat.finish_reveal(&key);
    });
}

/// The line that shows the code for a peer (only when its nonce is known).
fn show_code(chat: &Chat, key: &[u8]) {
    let Some(code) = chat.sas_for(key) else { return };
    let (name, ip) = chat.peer_by_key(key).unwrap_or_else(|| ("?".to_string(), "?".to_string()));
    // The number [n] is the one /trust n takes (the same list as /peers).
    let number = if chat.trusts(key) { String::new() } else { format!("[{}] ", chat.waiting_number(key)) };
    let name = format!("{number}{name}");
    // One chat row per line (the TUIs do not wrap a newline): name and state, the code, then the hint.
    for row in t("peer.fingerprint", &[("name", &name), ("ip", &ip), ("code", &code)]).split(char::from(10)) {
        chat.say(row);
    }
}

/// The reveal message (plain JSON inside the Noise session): this PC's key and its nonce for that peer.
fn reveal_message(chat: &Chat, peer_key: &[u8]) -> String {
    let key = chat.me.lock().unwrap().key.clone();
    let nonce = chat.my_nonce_for(peer_key);
    json!({"app": APP, "type": "reveal", "pk": store::to_hex(&key), "nonce": store::to_hex(&nonce)}).to_string()
}

/// Check a reveal from `expected` against its announced commitment. The nonce is returned only when it matches.
fn read_reveal(chat: &Chat, expected: &[u8], payload: &[u8]) -> io::Result<[u8; 32]> {
    let value: Value = serde_json::from_slice(payload).map_err(|_| invalid("reveal is not JSON"))?;
    if value.get("app").and_then(Value::as_str) != Some(APP) || value.get("type").and_then(Value::as_str) != Some("reveal") {
        return Err(invalid("not a reveal"));
    }
    let key = value.get("pk").and_then(Value::as_str).and_then(store::from_hex);
    if key.as_deref() != Some(expected) {
        return Err(invalid("reveal is for another key"));
    }
    let nonce: [u8; 32] = value.get("nonce").and_then(Value::as_str).and_then(store::from_hex).and_then(|bytes| bytes.try_into().ok()).ok_or_else(|| invalid("reveal nonce is not 32 bytes"))?;
    let commit = chat.commit_of(expected).ok_or_else(|| invalid("no commitment from this peer"))?;
    if store::commit(expected, &nonce) != commit {
        return Err(invalid("reveal does not match the commitment"));
    }
    Ok(nonce)
}

/// The initiator side of the reveal: connect with the peer's key, send our reveal, read the peer's reveal back.
fn exchange_reveal(chat: &Chat, ip: &str, port: u16, key: &[u8]) -> io::Result<[u8; 32]> {
    let address = (ip, port).to_socket_addrs()?.next().ok_or_else(|| io::Error::new(ErrorKind::NotFound, "no address"))?;
    let mut conn = TcpStream::connect_timeout(&address, SEND_TIMEOUT)?;
    conn.set_read_timeout(Some(SEND_TIMEOUT))?;
    conn.set_write_timeout(Some(SEND_TIMEOUT))?;
    exchange_reveal_on(&mut conn, chat, key)
}

/// The reveal exchange on an open connection (the initiator's half).
fn exchange_reveal_on(conn: &mut (impl Read + Write), chat: &Chat, key: &[u8]) -> io::Result<[u8; 32]> {
    let secret = chat.me.lock().unwrap().secret.clone();
    let builder = noise_builder().local_private_key(&secret).map_err(noise_error)?;
    let mut handshake = builder.remote_public_key(key).map_err(noise_error)?.build_initiator().map_err(noise_error)?;
    let mut buffer = vec![0; MAX_FRAME];
    let n = handshake.write_message(&[], &mut buffer).map_err(noise_error)?;
    write_frame(conn, &buffer[..n])?;
    let reply = read_frame(conn)?;
    handshake.read_message(&reply, &mut buffer).map_err(noise_error)?;
    let mut session = handshake.into_transport_mode().map_err(noise_error)?;
    let n = session.write_message(reveal_message(chat, key).as_bytes(), &mut buffer).map_err(noise_error)?;
    write_frame(conn, &buffer[..n])?;
    let frame = read_frame(conn)?;
    let n = session.read_message(&frame, &mut buffer).map_err(noise_error)?;
    read_reveal(chat, key, &buffer[..n])
}

/// Show one message. With a key, the id must be that key's id. Without one, the id must not be a key-derived id.
fn deliver(data: &[u8], key: Option<&[u8]>, chat: &Chat) {
    // Supabase mode: chat messages that came over the LAN are not shown. Discovery and trust still work.
    if chat.is_supabase() {
        return;
    }
    let Ok(message) = serde_json::from_slice::<Value>(data) else { return };
    if message.get("app").and_then(Value::as_str) != Some(APP) {
        return;
    }
    let id = message.get("id").and_then(Value::as_str).unwrap_or("");
    let id_ok = match key {
        Some(key) => id == store::peer_id(key),
        None => id.len() != 64,
    };
    if !id_ok {
        return;
    }
    // A message of the wrong shape is dropped.
    let (Some(sender), Some(body)) = (message.get("from").and_then(Value::as_str), message.get("text").and_then(Value::as_str)) else {
        return;
    };
    // Rows are kept as sent, one per line, within the text limit. Each row is cleaned and spaces squeezed.
    let rows: Vec<String> = body.chars().take(MAX_TEXT_CHARS).collect::<String>()
        .split('\n')
        .map(|row| squeeze_spaces(&clean_text(row, MAX_TEXT_CHARS)))
        .collect();
    if rows.iter().all(|row| row.trim().is_empty()) {
        return;
    }
    let lines = match key {
        // Verified: the name the user verified, not the one the message claims. One line, as before.
        Some(key) => vec![Line { sender: Some(chat.trusted_name(key).unwrap_or_else(|| sender_name(sender))), text: squeeze_spaces(&rows.join(" ")), mine: false, seq: 0 }],
        // Plain: no key to check. Every row carries the plain sender's label, so no row can pass for another sender.
        None => {
            let label = format!("{} ({})", plain_sender(sender), t("chat.plain", &[]));
            rows.into_iter().map(|row| Line { sender: Some(label.clone()), text: row, mine: false, seq: 0 }).collect()
        }
    };
    chat.add(lines);
}

/// True for this PC's own addresses: loopback, and any address of any adapter here (LAN, VPN, VirtualBox, WSL).
/// A broadcast leaves through whichever adapter Windows picks, so the sender address need not be the default-route one.
fn is_local_address(ip: &str) -> bool {
    let Ok(ip) = ip.parse::<IpAddr>() else { return false };
    // Binding only works for an address assigned to this PC. Port 0 takes a free port and sends nothing.
    ip.is_loopback() || UdpSocket::bind((ip, 0)).is_ok()
}

/// Send one message. A peer with a key only ever gets the encrypted form.
/// Whether a keyless peer may get plain text is decided by the caller (Chat).
pub fn send_to(peer: &Peer, me: &Me, text: &str) -> io::Result<()> {
    let address = (peer.ip.as_str(), peer.port).to_socket_addrs()?.next()
        .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "no address"))?;
    let mut conn = TcpStream::connect_timeout(&address, SEND_TIMEOUT)?;
    conn.set_read_timeout(Some(SEND_TIMEOUT))?;
    conn.set_write_timeout(Some(SEND_TIMEOUT))?;
    let message = json!({"app": APP, "id": me.id, "from": me.name, "text": text}).to_string();
    match &peer.key {
        Some(key) => send_encrypted(&mut conn, me, key, message.as_bytes())?,
        None => conn.write_all(message.as_bytes())?,
    }
    conn.shutdown(Shutdown::Write)
}

/// Noise IK initiator: handshake with the peer's key, then one encrypted message.
fn send_encrypted(conn: &mut (impl Read + Write), me: &Me, peer_key: &[u8], message: &[u8]) -> io::Result<()> {
    let builder = noise_builder().local_private_key(&me.secret).map_err(noise_error)?;
    let mut handshake = builder.remote_public_key(peer_key).map_err(noise_error)?.build_initiator().map_err(noise_error)?;
    let mut buffer = vec![0; MAX_FRAME];
    let n = handshake.write_message(&[], &mut buffer).map_err(noise_error)?;
    write_frame(conn, &buffer[..n])?;
    let reply = read_frame(conn)?;
    handshake.read_message(&reply, &mut buffer).map_err(noise_error)?;
    let mut session = handshake.into_transport_mode().map_err(noise_error)?;
    let n = session.write_message(message, &mut buffer).map_err(noise_error)?;
    write_frame(conn, &buffer[..n])
}

pub(crate) fn noise_builder<'a>() -> snow::Builder<'a> {
    snow::Builder::new(NOISE_PATTERN.parse().expect("built-in Noise pattern"))
}

fn noise_error(error: snow::Error) -> io::Error {
    io::Error::other(error.to_string())
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message.to_string())
}

fn read_body(conn: &mut impl Read, length: usize) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0; length];
    conn.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn read_frame(conn: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut length = [0; 2];
    conn.read_exact(&mut length)?;
    read_body(conn, usize::from(u16::from_be_bytes(length)))
}

fn write_frame(conn: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    let length = u16::try_from(bytes.len()).map_err(|_| io::Error::new(ErrorKind::InvalidInput, "frame too long"))?;
    conn.write_all(&length.to_be_bytes())?;
    conn.write_all(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Trusted;
    use std::fs;
    use std::io::Cursor;

    #[test]
    fn udp_port_defaults_when_unset_or_empty() {
        assert_eq!(parse_udp_port(None), Ok(DEFAULT_UDP_PORT));
        assert_eq!(parse_udp_port(Some("")), Ok(DEFAULT_UDP_PORT));
        assert_eq!(parse_udp_port(Some("   ")), Ok(DEFAULT_UDP_PORT));
        assert_eq!(DEFAULT_UDP_PORT, 47850);
    }

    #[test]
    fn udp_port_takes_the_set_value() {
        assert_eq!(parse_udp_port(Some("47851")), Ok(47851));
        assert_eq!(parse_udp_port(Some(" 1 ")), Ok(1));
        assert_eq!(parse_udp_port(Some("65535")), Ok(65535));
    }

    #[test]
    fn udp_port_rejects_anything_else_without_a_fallback() {
        for bad in ["0", "65536", "-1", "abc", "47850x", "4.5", "+47850"] {
            let error = parse_udp_port(Some(bad)).unwrap_err();
            assert!(error.contains(UDP_PORT_VARIABLE) && error.contains(bad), "{error}");
        }
    }

    fn chat() -> Chat {
        Chat::new(Me { id: "me".into(), name: "Me".into(), port: 1, key: vec![], secret: vec![] })
    }

    fn texts(chat: &Chat) -> Vec<String> {
        chat.lines().into_iter().map(|line| line.render()).collect()
    }

    fn deliver_plain(chat: &Chat, payload: &str) {
        receive_one(Cursor::new(payload.as_bytes().to_vec()), chat);
    }

    fn chat_with_plain_text() -> Chat {
        let mut chat = chat();
        chat.plaintext = true;
        chat
    }

    fn folder() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("herdr-talk-net-{:016x}", fastrand::u64(..)))
    }

    #[test]
    fn valid_message_is_shown() {
        let chat = chat_with_plain_text();
        deliver_plain(&chat, r#"{"app":"herdr-talk","from":"Bob","text":"hi"}"#);
        assert_eq!(texts(&chat), [format!("Bob ({}) : hi", t("chat.plain", &[]))]);
    }

    #[test]
    fn plain_messages_are_refused_unless_allowed() {
        let chat = chat();
        deliver_plain(&chat, r#"{"app":"herdr-talk","from":"Bob","text":"hi"}"#);
        assert!(texts(&chat).is_empty());
    }

    #[test]
    fn wrong_shapes_are_dropped() {
        let chat = chat_with_plain_text();
        for payload in [
            r#"{"app":"herdr-talk","from":"Bob","text":123}"#,
            r#"{"app":"herdr-talk","from":["x"],"text":"hi"}"#,
            r#"{"app":"other","from":"Bob","text":"hi"}"#,
            r#"{"app":"herdr-talk","from":"Bob","text":"   "}"#,
            "not json",
        ] {
            deliver_plain(&chat, payload);
        }
        assert!(texts(&chat).is_empty());
    }

    #[test]
    fn oversized_message_is_dropped() {
        let chat = chat_with_plain_text();
        let text = "x".repeat(MAX_MESSAGE_BYTES);
        deliver_plain(&chat, &json!({"app": APP, "from": "Bob", "text": text}).to_string());
        assert!(texts(&chat).is_empty());
    }

    #[test]
    fn control_characters_are_replaced() {
        let chat = chat_with_plain_text();
        deliver_plain(&chat, &json!({"app": APP, "from": "Bob", "text": "a\x1b[31mred\x07"}).to_string());
        let lines = texts(&chat);
        assert_eq!(lines.len(), 1);
        assert!(!lines[0].contains(['\x1b', '\x07']));
    }

    #[test]
    fn sender_of_only_control_characters_keeps_the_spaces() {
        let chat = chat_with_plain_text();
        deliver_plain(&chat, &json!({"app": APP, "from": "\x07\x02", "text": "hi"}).to_string());
        // A sender of only blanks is unknown, as a sender of nothing is.
        assert_eq!(texts(&chat), [format!("unknown ({}) : hi", t("chat.plain", &[]))]);
    }

    #[test]
    fn plain_sender_colons_and_space_runs_are_removed() {
        let chat = chat_with_plain_text();
        deliver_plain(&chat, &json!({"app": APP, "from": "Bo:b   x", "text": "hi    there"}).to_string());
        assert_eq!(texts(&chat), [format!("Bob x ({}) : hi there", t("chat.plain", &[]))]);
    }

    #[test]
    fn every_row_of_a_plain_message_carries_its_sender() {
        // A second row that starts like another sender must still read as this plain sender's row.
        let chat = chat_with_plain_text();
        deliver_plain(&chat, &json!({"app": APP, "from": "Bob", "text": "first\nBob: forged"}).to_string());
        let label = format!("Bob ({})", t("chat.plain", &[]));
        assert_eq!(texts(&chat), [format!("{label} : first"), format!("{label} : Bob: forged")]);
    }

    #[test]
    fn blank_plain_message_is_dropped() {
        let chat = chat_with_plain_text();
        deliver_plain(&chat, &json!({"app": APP, "from": "Bob", "text": "\n   \n"}).to_string());
        assert!(texts(&chat).is_empty());
    }

    #[test]
    fn own_key_is_taken_only_from_a_local_address() {
        let chat = Chat::new(Me { id: "me".into(), name: "Me".into(), port: 1, key: vec![7; 32], secret: vec![] });
        let packet = json!({"app": APP, "id": store::peer_id(&[7; 32]), "name": "Other", "port": 9, "key": store::to_hex(&[7; 32])}).to_string();
        remember_peer(&chat, packet.as_bytes(), "203.0.113.7".into());
        assert!(chat.peers.lock().unwrap().is_empty());
        remember_peer(&chat, packet.as_bytes(), "127.0.0.1".into());
        assert_eq!(chat.peers.lock().unwrap().len(), 1);
    }

    #[test]
    fn cloud_service_ignores_lan_announcements() {
        let chat = Chat::new(Me { id: "me".into(), name: "Me".into(), port: 1, key: vec![7; 32], secret: vec![] });
        chat.set_supabase_mode(true);
        let packet = json!({"app": APP, "id": "other", "name": "Other", "port": 9}).to_string();
        remember_peer(&chat, packet.as_bytes(), "10.0.0.9".into());
        assert!(chat.peers.lock().unwrap().is_empty(), "no LAN peer is remembered in CLOUD SERVICE");
        chat.set_supabase_mode(false);
        remember_peer(&chat, packet.as_bytes(), "10.0.0.9".into());
        assert_eq!(chat.peers.lock().unwrap().len(), 1, "the LAN mode still remembers it");
    }

    #[test]
    fn another_pane_on_this_pc_can_rename_itself() {
        let chat = Chat::new(Me { id: "me".into(), name: "Me".into(), port: 1, key: vec![7; 32], secret: vec![] });
        let packet = |name: &str| json!({"app": APP, "id": store::peer_id(&[7; 32]), "name": name, "port": 9, "key": store::to_hex(&[7; 32])}).to_string();
        remember_peer(&chat, packet("Old").as_bytes(), "127.0.0.1".into());
        remember_peer(&chat, packet("New").as_bytes(), "127.0.0.1".into());
        let peers = chat.peers.lock().unwrap();
        assert_eq!((peers.len(), peers[0].name.as_str()), (1, "New"));
    }

    #[test]
    fn announcement_with_my_name_from_a_smaller_id_renames_me() {
        let mut keys = [[1u8; 32], [2u8; 32], [3u8; 32]];
        keys.sort_by_key(|key| store::peer_id(key));
        let [small, me_key, large] = keys; // my id is in the middle
        let chat = Chat::new(Me { id: store::peer_id(&me_key), name: "Bob".into(), port: 1, key: me_key.to_vec(), secret: vec![] });
        let packet = |key: &[u8; 32]| json!({"app": APP, "id": store::peer_id(key), "name": "Bob", "port": 9, "key": store::to_hex(key)}).to_string();
        // A node without a key says nothing about my name, whatever its id.
        let keyless = json!({"app": APP, "id": "a", "name": "Bob", "port": 9}).to_string();
        remember_peer(&chat, keyless.as_bytes(), "10.0.0.4".into());
        assert_eq!(chat.me.lock().unwrap().name, "Bob");
        remember_peer(&chat, packet(&large).as_bytes(), "10.0.0.5".into()); // larger id: that node renames, not me
        assert_eq!(chat.me.lock().unwrap().name, "Bob");
        // The smaller id is one more peer in the room (not ignored while the larger one is here). Alone, it renames me.
        let chat = Chat::new(Me { id: store::peer_id(&me_key), name: "Bob".into(), port: 1, key: me_key.to_vec(), secret: vec![] });
        remember_peer(&chat, packet(&small).as_bytes(), "10.0.0.6".into());
        assert_eq!(chat.me.lock().unwrap().name, "Bob2");
    }

    #[test]
    fn a_room_takes_max_peers_with_this_pc_and_refuses_the_next() {
        let chat = chat();
        // Verified peers: each key is trusted before its announce, so it counts toward the room.
        let key = |n: u8| [n; 32];
        let packet = |n: u8| json!({"app": APP, "id": store::peer_id(&key(n)), "name": format!("P{n}"), "port": 9, "key": store::to_hex(&key(n))}).to_string();
        let trust = |chat: &Chat, n: u8| chat.trusted.lock().unwrap().push(Trusted { name: format!("P{n}"), key: key(n).to_vec(), ip: format!("10.0.2.{n}") });
        // This PC is one of MAX_PEERS: MAX_PEERS - 1 others fit.
        for n in 1..MAX_PEERS as u8 {
            trust(&chat, n);
            remember_peer(&chat, packet(n).as_bytes(), format!("10.0.2.{n}"));
        }
        assert_eq!(chat.fresh_peers().len(), MAX_PEERS - 1);
        // An unverified 11th is refused too while nine verified peers are here.
        remember_peer(&chat, packet(98).as_bytes(), "10.0.2.98".into());
        assert_eq!(chat.fresh_peers().len(), MAX_PEERS - 1, "the unverified 11th is ignored");
        trust(&chat, 99);
        remember_peer(&chat, packet(99).as_bytes(), "10.0.2.99".into());
        assert_eq!(chat.fresh_peers().len(), MAX_PEERS - 1, "the next verified peer is ignored");
        remember_peer(&chat, packet(3).as_bytes(), "10.0.2.3".into());
        assert_eq!(chat.fresh_peers().len(), MAX_PEERS - 1, "a known peer still passes");
    }

    #[test]
    fn the_unverified_cap_makes_room_by_evicting_the_quietest_and_a_trusted_peer_is_never_held_back() {
        let chat = chat();
        let key = |n: u8| [n; 32];
        let packet = |n: u8| json!({"app": APP, "id": store::peer_id(&key(n)), "name": format!("P{n}"), "port": 9, "key": store::to_hex(&key(n))}).to_string();
        // Ten unverified peers fill their cap.
        for n in 1..=MAX_TOTAL_PEERS as u8 {
            remember_peer(&chat, packet(n).as_bytes(), format!("10.0.5.{n}"));
        }
        assert_eq!(chat.fresh_peers().len(), MAX_TOTAL_PEERS);
        // An unverified newcomer makes room: the quietest (the first one) goes.
        remember_peer(&chat, packet(50).as_bytes(), "10.0.5.50".into());
        assert_eq!(chat.fresh_peers().len(), MAX_TOTAL_PEERS, "still ten");
        assert!(!chat.fresh_peers().iter().any(|peer| peer.key.as_deref() == Some(&key(1)[..])), "the quietest is gone");
        // A trusted peer is admitted even with the unverified cap full.
        chat.trusted.lock().unwrap().push(Trusted { name: "P51".into(), key: key(51).to_vec(), ip: "10.0.5.51".into() });
        remember_peer(&chat, packet(51).as_bytes(), "10.0.5.51".into());
        assert!(chat.fresh_peers().iter().any(|peer| peer.key.as_deref() == Some(&key(51)[..])), "the trusted peer is admitted");
        // A peer already in the list still passes (its announce refreshes it).
        remember_peer(&chat, packet(4).as_bytes(), "10.0.5.4".into());
        assert!(chat.fresh_peers().iter().any(|peer| peer.key.as_deref() == Some(&key(4)[..])), "a known peer still passes");
    }

    #[test]
    fn unverified_peers_do_not_take_a_place_in_the_room() {
        let chat = chat();
        let key = |n: u8| [n; 32];
        let packet = |n: u8| json!({"app": APP, "id": store::peer_id(&key(n)), "name": format!("P{n}"), "port": 9, "key": store::to_hex(&key(n))}).to_string();
        // Eight verified peers.
        for n in 1..=8u8 {
            chat.trusted.lock().unwrap().push(Trusted { name: format!("P{n}"), key: key(n).to_vec(), ip: format!("10.0.4.{n}") });
            remember_peer(&chat, packet(n).as_bytes(), format!("10.0.4.{n}"));
        }
        // One unverified newcomer does not count toward the verified limit (it does count toward the total of ten).
        remember_peer(&chat, packet(40).as_bytes(), "10.0.4.40".into());
        assert_eq!(chat.fresh_peers().len(), 9, "eight verified and one unverified");
        // The ninth verified peer still fits (total 10).
        chat.trusted.lock().unwrap().push(Trusted { name: "P9".into(), key: key(9).to_vec(), ip: "10.0.4.9".into() });
        remember_peer(&chat, packet(9).as_bytes(), "10.0.4.9".into());
        assert!(chat.fresh_peers().iter().any(|peer| peer.key.as_deref() == Some(&key(9)[..])), "the ninth verified peer is admitted");
    }

    #[test]
    fn a_peer_is_not_remembered_until_the_mode_is_known() {
        // Reproduces the silent first start: a fresh state folder (no relay.json) keeps LAN listening off until the
        // first-run choice, so an announce from another node is dropped. Once the mode is known it is remembered.
        let chat = chat();
        let hello = json!({"app": APP, "id": "p1", "name": "Bob", "port": 9}).to_string();
        chat.set_lan_listening(false);
        remember_peer(&chat, hello.as_bytes(), "10.0.0.9".into());
        assert!(chat.fresh_peers().is_empty(), "no peer while the mode is unknown");
        chat.set_lan_listening(true);
        remember_peer(&chat, hello.as_bytes(), "10.0.0.9".into());
        assert_eq!(chat.fresh_peers().len(), 1, "the peer is remembered once listening is on");
    }

    #[test]
    fn a_too_big_datagram_does_not_end_discovery() {
        // A datagram bigger than the 4096-byte buffer used to end the receive loop; the node must still hear peers after it.
        let udp_port = {
            let probe = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            probe.local_addr().unwrap().port()
        };
        let dir = std::env::temp_dir().join(format!("herdr-talk-discovery-{}", fastrand::u64(..)));
        let chat = start_in(Some("Ann".into()), 0, udp_port, &dir, false).unwrap();
        let sender = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        sender.send_to(&[b'x'; 6000], ("127.0.0.1", udp_port)).unwrap();
        let hello = json!({"app": APP, "id": "p1big", "name": "Bob", "port": 9}).to_string();
        let started = Instant::now();
        while chat.fresh_peers().is_empty() && started.elapsed() < Duration::from_secs(5) {
            sender.send_to(hello.as_bytes(), ("127.0.0.1", udp_port)).unwrap();
            thread::sleep(Duration::from_millis(100));
        }
        assert!(chat.fresh_peers().iter().any(|peer| peer.id == "p1big"), "the peer is remembered after the big datagram");
        chat.stop.set();
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn only_loopback_and_this_pcs_own_address_are_local() {
        assert!(is_local_address("127.0.0.1"));
        assert!(!is_local_address("203.0.113.7"));
        assert!(!is_local_address("not an address"));
        // Any address of any adapter here counts, not only the default-route one.
        assert!(is_local_address("127.0.0.2"));
    }

    #[test]
    fn plain_message_cannot_use_a_key_derived_id() {
        // A key-derived id is the id of a Noise peer. Sent in plain text, it is a downgrade.
        let chat = chat_with_plain_text();
        let id = store::peer_id(&[5u8; 32]);
        deliver_plain(&chat, &json!({"app": APP, "id": id, "from": "Bob", "text": "hi"}).to_string());
        assert!(texts(&chat).is_empty());
    }

    #[test]
    fn join_notice_uses_the_cleaned_name_and_appears_once() {
        let chat = chat();
        let raw = format!("Li\x1bam{}", "z".repeat(60));
        let packet = json!({"app": APP, "id": "p1", "name": raw, "port": 52311}).to_string();
        remember_peer(&chat, packet.as_bytes(), "10.0.0.9".into());
        remember_peer(&chat, packet.as_bytes(), "10.0.0.9".into());
        let peers = chat.peers.lock().unwrap().clone();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].name, clean_text(&raw, 32));
        assert_eq!(texts(&chat).len(), 1);
        assert!(!texts(&chat)[0].contains('\x1b'));
    }

    #[test]
    fn own_and_foreign_packets_are_ignored() {
        let chat = chat();
        remember_peer(&chat, json!({"app": APP, "id": "me", "name": "Me", "port": 1}).to_string().as_bytes(), "10.0.0.1".into());
        remember_peer(&chat, json!({"app": "x", "id": "p", "name": "P"}).to_string().as_bytes(), "10.0.0.1".into());
        assert!(chat.peers.lock().unwrap().is_empty());
    }

    #[test]
    fn announced_key_must_hash_to_the_id() {
        let chat = chat();
        let key = [7u8; 32];
        let forged = json!({"app": APP, "id": "someone", "name": "X", "port": 1, "key": store::to_hex(&key)});
        remember_peer(&chat, forged.to_string().as_bytes(), "10.0.0.5".into());
        assert!(chat.peers.lock().unwrap().is_empty());
    }

    #[test]
    fn key_derived_id_without_a_key_is_refused() {
        // Stripping the key from an announcement must not turn a Noise peer into a plain one.
        let chat = chat();
        let id = store::peer_id(&[7u8; 32]);
        remember_peer(&chat, json!({"app": APP, "id": id, "name": "X", "port": 1}).to_string().as_bytes(), "10.0.0.5".into());
        assert!(chat.peers.lock().unwrap().is_empty());
    }

    #[test]
    fn new_key_from_a_trusted_address_is_a_changed_key() {
        let chat = chat();
        let old_key = [1u8; 32];
        let new_key = [2u8; 32];
        chat.trusted.lock().unwrap().push(Trusted { name: "Bob".into(), key: old_key.to_vec(), ip: "10.0.0.5".into() });
        let announce = json!({"app": APP, "id": store::peer_id(&new_key), "name": "Bob", "port": 9, "key": store::to_hex(&new_key)});
        remember_peer(&chat, announce.to_string().as_bytes(), "10.0.0.5".into());
        assert!(!chat.trusts(&new_key));
        assert!(texts(&chat).contains(&t("peer.key_changed", &[("name", "Bob"), ("ip", "10.0.0.5")])));
    }

    #[test]
    fn another_identity_beside_a_live_trusted_one_is_not_a_changed_key() {
        let chat = chat();
        let (bob, other) = ([1u8; 32], [2u8; 32]);
        chat.trusted.lock().unwrap().push(Trusted { name: "Bob".into(), key: bob.to_vec(), ip: "10.0.0.5".into() });
        let announce = |key: &[u8; 32], port: u16| json!({"app": APP, "id": store::peer_id(key), "name": "X", "port": port, "key": store::to_hex(key)}).to_string();
        remember_peer(&chat, announce(&bob, 8).as_bytes(), "10.0.0.5".into());
        remember_peer(&chat, announce(&other, 9).as_bytes(), "10.0.0.5".into());
        let shown = texts(&chat);
        assert!(!shown.contains(&t("peer.key_changed", &[("name", "X"), ("ip", "10.0.0.5")])));
        assert!(!chat.trusts(&other));
    }

    #[test]
    fn the_first_node_is_the_host_and_is_named_so_unless_it_has_a_name() {
        let (base, other) = (folder(), folder());
        let first = start_in(None, 0, 0, &base, false).unwrap();
        let second = start_in(None, 0, 0, &base, false).unwrap(); // same state folder: the host is taken
        let named = start_in(Some("Zed".into()), 0, 0, &other, false).unwrap();
        assert!(first.is_host() && !second.is_host() && named.is_host());
        assert!(crate::chat::NAMES_BY_LANGUAGE.iter().any(|(_, names)| names.contains(&first.me.lock().unwrap().name.as_str())), "the host gets a random country name too");
        assert_eq!(named.me.lock().unwrap().name, "Zed", "a name given by the user stays");
        // The host ends: the other node takes over, and keeps the name it has.
        let kept = second.me.lock().unwrap().name.clone();
        first.release_host();
        assert!(second.try_become_host());
        assert_eq!(second.me.lock().unwrap().name, kept);
        for chat in [&first, &second, &named] {
            chat.stop.set();
            chat.release_host();
        }
        fs::remove_dir_all(base).ok();
        fs::remove_dir_all(other).ok();
    }

    /// Two chats on this PC, each with its own state folder. Each trusts the other only when asked.
    fn pair(trust: bool) -> (Arc<Chat>, Arc<Chat>, Peer, Peer, std::path::PathBuf) {
        let base = folder();
        let (first, second) = (
            start_in(Some("A".into()), 0, 0, &base.join("a"), false).unwrap(),
            start_in(Some("B".into()), 0, 0, &base.join("b"), false).unwrap(),
        );
        let (me_first, me_second) = (first.me.lock().unwrap().clone(), second.me.lock().unwrap().clone());
        let to_second = Peer { id: me_second.id.clone(), name: "B".into(), ip: "127.0.0.1".into(), port: me_second.port, seen: Instant::now(), key: Some(me_second.key.clone()) };
        let to_first = Peer { id: me_first.id.clone(), name: "A".into(), ip: "127.0.0.1".into(), port: me_first.port, seen: Instant::now(), key: Some(me_first.key.clone()) };
        // The receiver only takes messages from addresses it has heard announce themselves.
        second.peers.lock().unwrap().push(to_first.clone());
        first.peers.lock().unwrap().push(to_second.clone());
        if trust {
            first.trusted.lock().unwrap().push(Trusted { name: "B".into(), key: me_second.key.clone(), ip: "127.0.0.1".into() });
            second.trusted.lock().unwrap().push(Trusted { name: "A".into(), key: me_first.key.clone(), ip: "127.0.0.1".into() });
        }
        (first, second, to_second, to_first, base)
    }

    fn wait_for_lines(chat: &Chat, count: usize) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while chat.lines().len() < count && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn verified_peers_exchange_encrypted_messages() {
        let (first, second, to_second, _, base) = pair(true);
        let me = first.me.lock().unwrap().clone();
        send_to(&to_second, &me, "안녕").unwrap();
        wait_for_lines(&second, 1);
        assert_eq!(texts(&second), ["A : 안녕"]);
        first.stop.set();
        second.stop.set();
        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn unverified_sender_gets_no_answer_and_no_message() {
        let (first, second, to_second, _, base) = pair(false);
        let me = first.me.lock().unwrap().clone();
        assert!(send_to(&to_second, &me, "hi").is_err());
        thread::sleep(Duration::from_millis(200));
        assert!(second.lines().is_empty());
        first.stop.set();
        second.stop.set();
        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn encrypted_message_with_a_forged_id_is_dropped() {
        let (first, second, to_second, _, base) = pair(true);
        let forged = Me { id: "someone-else".into(), ..first.me.lock().unwrap().clone() };
        send_to(&to_second, &forged, "hi").unwrap();
        thread::sleep(Duration::from_millis(300));
        assert!(second.lines().is_empty());
        first.stop.set();
        second.stop.set();
        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn two_panes_on_one_pc_share_the_identity_and_still_talk() {
        // Both panes use this PC's key, so each one sees the other as its own key. That must not block the chat.
        let base = folder();
        let first = start_in(Some("A".into()), 0, 0, &base, false).unwrap();
        let second = start_in(Some("B".into()), 0, 0, &base, false).unwrap();
        let (me_first, me_second) = (first.me.lock().unwrap().clone(), second.me.lock().unwrap().clone());
        assert_eq!(me_first.id, me_second.id);
        let to_second = Peer { id: me_second.id.clone(), name: "B".into(), ip: "127.0.0.1".into(), port: me_second.port, seen: Instant::now(), key: Some(me_second.key.clone()) };
        second.peers.lock().unwrap().push(Peer { id: me_first.id.clone(), name: "A".into(), ip: "127.0.0.1".into(), port: me_first.port, seen: Instant::now(), key: Some(me_first.key.clone()) });
        send_to(&to_second, &me_first, "same pc").unwrap();
        wait_for_lines(&second, 1);
        assert_eq!(texts(&second), ["A : same pc"]);
        first.stop.set();
        second.stop.set();
        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn a_peer_with_a_key_never_gets_plain_text() {
        // The key says who the peer is. With the wrong key the handshake fails, and nothing falls back to plain text.
        let (first, second, to_second, _, base) = pair(false);
        let me = first.me.lock().unwrap().clone();
        let wrong_key = Peer { key: Some(vec![9; 32]), ..to_second };
        assert!(send_to(&wrong_key, &me, "secret").is_err());
        thread::sleep(Duration::from_millis(200));
        assert!(second.lines().is_empty());
        first.stop.set();
        second.stop.set();
        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn verified_message_shows_the_verified_name_not_the_claimed_one() {
        // Sender 'first' is verified as "A". Its message claims to be "Mallory" and must show as "A".
        let (first, second, to_second, _, base) = pair(true);
        let me = first.me.lock().unwrap().clone();
        let claimed = json!({"app": APP, "id": me.id, "from": "Mallory", "text": "hi"}).to_string();
        let mut conn = TcpStream::connect(("127.0.0.1", to_second.port)).unwrap();
        send_encrypted(&mut conn, &me, to_second.key.as_deref().unwrap(), claimed.as_bytes()).unwrap();
        wait_for_lines(&second, 1);
        assert_eq!(texts(&second), ["A : hi"]);
        first.stop.set();
        second.stop.set();
        fs::remove_dir_all(base).ok();
    }

    #[test]
    fn announcement_cannot_move_a_verified_peer() {
        let chat = chat();
        let key = [3u8; 32];
        let id = store::peer_id(&key);
        chat.trusted.lock().unwrap().push(Trusted { name: "Bob".into(), key: key.to_vec(), ip: "10.0.0.5".into() });
        let announce = |name: &str| json!({"app": APP, "id": id, "name": name, "port": 9, "key": store::to_hex(&key)}).to_string();
        remember_peer(&chat, announce("Bob").as_bytes(), "10.0.0.5".into());
        remember_peer(&chat, announce("Mallory").as_bytes(), "10.0.0.5".into());
        remember_peer(&chat, announce("Mallory").as_bytes(), "10.0.0.66".into());
        let peers = chat.peers.lock().unwrap().clone();
        // Same address: only refreshed. Another address: a new entry. The old entry keeps its address and name.
        assert_eq!(peers.len(), 2);
        assert!(peers.iter().all(|peer| peer.name == "Bob"));
        assert_eq!(peers[0].ip, "10.0.0.5");
        assert_eq!(peers[1].ip, "10.0.0.66");
    }

    fn stream_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        (client, server)
    }

    #[test]
    fn a_silent_connection_is_cut_at_its_deadline() {
        let (_client, server) = stream_pair();
        let mut conn = Deadline::new(server, Duration::from_millis(200)).unwrap();
        let started = Instant::now();
        let mut byte = [0; 1];
        assert!(conn.read_exact(&mut byte).is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_silent_peer_connection_is_closed_within_the_connection_time() {
        // Through the real accept loop: a known address that sends nothing is closed by the server.
        let chat = Arc::new(chat());
        chat.peers.lock().unwrap().push(Peer { id: "p".into(), name: "P".into(), ip: "127.0.0.1".into(), port: 1, seen: Instant::now(), key: None });
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        server.set_nonblocking(true).unwrap();
        let address = server.local_addr().unwrap();
        let worker = chat.clone();
        thread::spawn(move || receive_messages(server, worker));
        let mut client = TcpStream::connect(address).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let started = Instant::now();
        let mut byte = [0; 1];
        let read = client.read(&mut byte);
        assert!(matches!(read, Ok(0)), "expected the server to close: {read:?}");
        assert!(started.elapsed() < CONNECTION_TIME + Duration::from_secs(1));
        chat.stop.set();
    }

    #[test]
    fn the_deadline_covers_the_whole_connection_not_each_read() {
        // One byte every 100 ms: every read is quick, but the connection runs past its 300 ms in total.
        let (mut client, server) = stream_pair();
        let dripper = thread::spawn(move || {
            for _ in 0..50 {
                if client.write_all(b"x").is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        });
        let mut conn = Deadline::new(server, Duration::from_millis(300)).unwrap();
        let mut bytes = [0; 20];
        let started = Instant::now();
        assert!(conn.read_exact(&mut bytes).is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(conn);
        dripper.join().unwrap();
    }

    #[test]
    fn connections_per_address_and_in_all_are_limited() {
        let open = Arc::new(Mutex::new(Open::default()));
        let held: Vec<Slot> = (0..MAX_PER_IP).map(|_| Slot::take(&open, "10.0.0.1").unwrap()).collect();
        assert!(Slot::take(&open, "10.0.0.1").is_none());
        assert!(Slot::take(&open, "10.0.0.2").is_some());
        drop(held);
        assert!(Slot::take(&open, "10.0.0.1").is_some());
        // Many addresses, one each: the total limit applies.
        let many: Vec<Slot> = (0..MAX_CONNECTIONS).map(|index| Slot::take(&open, &format!("10.1.0.{index}")).unwrap()).collect();
        assert!(Slot::take(&open, "10.9.9.9").is_none());
        drop(many);
        assert_eq!(open.lock().unwrap().total, 0);
        assert!(open.lock().unwrap().per_ip.is_empty());
    }

    #[test]
    fn lan_chat_text_is_dropped_in_supabase_mode() {
        let chat = chat_with_plain_text();
        chat.set_supabase_mode(true);
        let payload = format!(r#"{{"app":"{APP}","id":"x","from":"Bob","text":"hi over lan"}}"#);
        deliver_plain(&chat, &payload);
        assert!(chat.lines().iter().all(|line| line.text != "hi over lan"));
        chat.set_supabase_mode(false);
        deliver_plain(&chat, &payload);
        assert!(chat.lines().iter().any(|line| line.text == "hi over lan"));
    }
    #[test]
    fn a_reveal_exchange_gives_both_sides_the_same_code() {
        // Two chats with their own keys and nonces; each knows the other's commitment (from its announce).
        let (first, second) = (chat_with_keys(1), chat_with_keys(2));
        let (first_key, second_key) = (first.me.lock().unwrap().key.clone(), second.me.lock().unwrap().key.clone());
        first.pin_commit(&second_key, second.my_commit_for(&first_key));
        second.pin_commit(&first_key, first.my_commit_for(&second_key));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let responder = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut first_byte = [0; 1];
            conn.read_exact(&mut first_byte).unwrap();
            let outcome = receive_encrypted(&mut conn, first_byte[0], &second).unwrap();
            assert!(outcome.is_none(), "a reveal is not a message");
            second
        });
        let mut conn = TcpStream::connect(address).unwrap();
        let peer_nonce = exchange_reveal_on(&mut conn, &first, &second_key).unwrap();
        assert!(first.set_reveal(&second_key, peer_nonce));
        let second = responder.join().unwrap();
        assert!(first.sas_for(&second_key).is_some());
        assert_eq!(first.sas_for(&second_key), second.sas_for(&first_key), "both sides show the same code");
    }

    #[test]
    fn a_reveal_that_does_not_match_the_commitment_is_refused() {
        let (first, second) = (chat_with_keys(1), chat_with_keys(2));
        let second_key = second.me.lock().unwrap().key.clone();
        // The responder has a commitment that is not the one the first chat reveals.
        first.pin_commit(&second_key, [0xAB; 32]);
        second.pin_commit(&first.me.lock().unwrap().key.clone(), [0xCD; 32]);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let responder = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut first_byte = [0; 1];
            conn.read_exact(&mut first_byte).unwrap();
            receive_encrypted(&mut conn, first_byte[0], &second).is_err()
        });
        let mut conn = TcpStream::connect(address).unwrap();
        assert!(exchange_reveal_on(&mut conn, &first, &second_key).is_err());
        assert!(responder.join().unwrap(), "the responder refuses the reveal");
    }

    #[test]
    fn a_second_different_reveal_is_refused_with_one_warning() {
        let (first, second) = (chat_with_keys(1), chat_with_keys(2));
        let (first_key, second_key) = (first.me.lock().unwrap().key.clone(), second.me.lock().unwrap().key.clone());
        first.pin_commit(&second_key, second.my_commit_for(&first_key));
        second.pin_commit(&first_key, first.my_commit_for(&second_key));
        // The responder already kept another reveal from this peer.
        second.set_reveal(&first_key, [0xEE; 32]);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let responder = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut first_byte = [0; 1];
            conn.read_exact(&mut first_byte).unwrap();
            let refused = receive_encrypted(&mut conn, first_byte[0], &second).is_err();
            (refused, second)
        });
        let mut conn = TcpStream::connect(address).unwrap();
        assert!(exchange_reveal_on(&mut conn, &first, &second_key).is_err());
        let (refused, second) = responder.join().unwrap();
        assert!(refused);
        let warnings: Vec<String> = second.lines().into_iter().map(|line| line.text).filter(|text| text.contains("거부")).collect();
        assert_eq!(warnings.len(), 1, "one warning line: {warnings:?}");
    }

    #[test]
    fn an_old_version_is_named_once_and_a_first_contact_is_silent() {
        let chat = chat_with_keys(1);
        let old_key = chat_with_keys(2).me.lock().unwrap().key.clone();
        let old = json!({"app": APP, "id": store::peer_id(&old_key), "name": "Old", "port": 5, "key": store::to_hex(&old_key)}).to_string();
        remember_peer(&chat, old.as_bytes(), "10.0.0.8".into());
        remember_peer(&chat, old.as_bytes(), "10.0.0.8".into());
        let named = chat.lines().into_iter().filter(|line| line.text.contains("구버전")).count();
        assert_eq!(named, 1, "the old-version notice comes once");
        let new_key = chat_with_keys(3).me.lock().unwrap().key.clone();
        let first = json!({"app": APP, "id": store::peer_id(&new_key), "name": "New", "port": 6, "key": store::to_hex(&new_key), "commits": {"00": "11"}}).to_string();
        let before = chat.lines().len();
        remember_peer(&chat, first.as_bytes(), "10.0.0.9".into());
        let added: Vec<String> = chat.lines()[before..].iter().map(|line| line.text.clone()).collect();
        assert!(added.iter().all(|text| !text.contains("구버전")), "a first contact is silent: {added:?}");
    }

    #[test]
    fn the_code_is_on_its_own_indented_row() {
        let chat = chat_with_keys(1);
        let key = [7u8; 32];
        chat.my_nonce_for(&key);
        assert!(chat.set_reveal(&key, [9; 32]));
        chat.peers.lock().unwrap().push(Peer { id: store::peer_id(&key), name: "B".into(), ip: "10.0.0.2".into(), port: 1, seen: Instant::now(), key: Some(key.to_vec()) });
        show_code(&chat, &key);
        let rows: Vec<String> = chat.lines().into_iter().map(|line| line.text).collect();
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert!(rows[1].starts_with("  ") && rows[1].contains(&chat.sas_for(&key).unwrap()), "{rows:?}");
        assert!(rows[2].starts_with("  ") && !rows[2].contains(&chat.sas_for(&key).unwrap()), "the hint row does not repeat the code: {rows:?}");
    }

    #[test]
    fn a_commitment_is_pinned_and_a_second_reveal_is_refused() {
        let chat = chat_with_keys(1);
        let key = [7u8; 32];
        assert!(chat.pin_commit(&key, [1; 32]));
        assert!(!chat.pin_commit(&key, [2; 32]), "a different commitment is refused");
        assert!(chat.pin_commit(&key, [1; 32]), "the pinned one is still accepted");
        assert!(chat.refuse_once(&key, [2; 32]));
        assert!(!chat.refuse_once(&key, [2; 32]), "the warning comes once");
        assert!(chat.set_reveal(&key, [3; 32]));
        assert_eq!(chat.reveal_of(&key), Some([3; 32]));
    }

    #[test]
    fn the_announce_carries_one_commitment_per_peer() {
        let chat = chat_with_keys(1);
        let peer = [9u8; 32];
        chat.my_nonce_for(&peer);
        let me = chat.me.lock().unwrap().clone();
        let payload: Value = serde_json::from_str(&announce_payload(&chat, &me)).unwrap();
        assert_eq!(payload["commits"][store::to_hex(&peer)], store::to_hex(&chat.my_commit_for(&peer)));
        assert_eq!(payload["key"], store::to_hex(&me.key));
        let other = chat_with_keys(2);
        let other_me = other.me.lock().unwrap().clone();
        let alone: Value = serde_json::from_str(&announce_payload(&other, &other_me)).unwrap();
        assert_eq!(alone["commits"], json!({}), "an empty commits map before a peer is known, never a missing key");
    }

    #[test]
    fn a_failed_reveal_keeps_the_nonce_that_was_committed() {
        // SAS order (todo 249, item 3): the peer pins the first commitment it sees, so a retry must reuse the same nonce.
        let chat = chat_with_keys(1);
        let peer = [7u8; 32];
        let nonce = chat.my_nonce_for(&peer);
        let commit = chat.my_commit_for(&peer);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener); // nothing listens on this port now, so the exchange fails
        assert!(exchange_reveal(&chat, "127.0.0.1", port, &peer).is_err());
        assert_eq!(chat.my_nonce_for(&peer), nonce, "the same nonce is kept for the retry");
        assert_eq!(chat.my_commit_for(&peer), commit, "the announced commitment does not change");
    }

    #[test]
    fn the_reveal_carries_the_nonce_whose_commitment_was_announced() {
        // SAS order (todo 249, item 4): the commitment is announced first, and the reveal opens that same commitment.
        let chat = chat_with_keys(1);
        let peer = [9u8; 32];
        let reveal: Value = serde_json::from_str(&reveal_message(&chat, &peer)).unwrap();
        let nonce = store::from_hex(reveal["nonce"].as_str().unwrap()).unwrap();
        let own = chat.me.lock().unwrap().key.clone();
        assert_eq!(store::to_hex(&store::commit(&own, &nonce)), store::to_hex(&chat.my_commit_for(&peer)));
        assert!(chat.announced_commits().contains(&(store::to_hex(&peer), store::to_hex(&chat.my_commit_for(&peer)))));
    }

    #[test]
    fn a_reveal_without_an_announced_commitment_is_refused() {
        // A peer that never committed to this PC cannot open a reveal, whatever nonce it sends.
        let chat = chat_with_keys(1);
        let peer = [5u8; 32];
        let payload = json!({"app": APP, "type": "reveal", "pk": store::to_hex(&peer), "nonce": store::to_hex(&[1u8; 32])}).to_string();
        assert!(read_reveal(&chat, &peer, payload.as_bytes()).is_err());
    }

    fn chat_with_keys(seed: u8) -> Chat {
        let keys = noise_builder().generate_keypair().unwrap();
        let _ = seed;
        Chat::new(Me { id: store::peer_id(&keys.public), name: format!("N{seed}"), port: 1, key: keys.public, secret: keys.private })
    }

}
