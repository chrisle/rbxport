//! Binding the two TCP ports a player connects to.
//!
//! A player first asks the port-query service which port the database server
//! is on, then opens a second connection there and speaks the message
//! protocol. Both are blocking threads: a session is one player, and a link
//! network has at most a handful.

use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use socket2::{SockRef, TcpKeepalive};

use crate::{kind, Message, GREETING, PORT_QUERY_REQUEST};

/// A player opens its session the moment it finds us and keeps it, idle
/// between one touch of the browser and the next (captured on a CDJ-3000).
/// rekordbox never hangs up on it; when we did after 30 s of quiet, the
/// deck tore the session down and the list it was showing went with it. So
/// a session lasts until the player ends it, and a player that vanished is
/// caught by TCP keepalive: a probe after this long with nothing heard, then
/// one every `KEEPALIVE_INTERVAL` until the stack gives up.
const KEEPALIVE_AFTER: Duration = Duration::from_secs(10);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);
/// How long a single read may block. Short enough to notice a shutdown.
const READ_TIMEOUT: Duration = Duration::from_millis(200);
/// A session's reassembly buffer never legitimately grows past this.
const MAX_PENDING: usize = 64 * 1024;
/// How long an idle accept loop sleeps before looking for a connection or
/// a stop again. The listeners are non-blocking and polled, because a
/// blocked `accept` only wakes for a connection, and the one `shutdown`
/// used to make to itself never arrives once the address the listener is
/// on has left the host (Wi-Fi turned off under a running LINK, #348): the
/// stop then waited forever and the ports stayed bound until the app quit.
const ACCEPT_POLL: Duration = Duration::from_millis(25);

/// Opens a session per connection. Implemented over the library index; kept
/// as a trait so the codec and the socket layer can be tested without one.
pub trait Handler: Send + Sync {
    fn open(&self) -> Box<dyn Session>;

    /// Opens a ready network session. Stateful handlers should override this
    /// to select readiness and session identity from one coherent snapshot.
    fn open_ready(&self) -> Option<Box<dyn Session>> {
        self.serving().then(|| self.open())
    }

    /// Whether the server is up for players: rekordbox starts its database
    /// server after its link is up and its exports are in, so before that
    /// a port query gets no answer. Serving from the start by default.
    fn serving(&self) -> bool {
        true
    }
}

/// One player's conversation. A menu request is answered with a count and
/// the rows come on a later render request, so a session remembers what was
/// asked last.
pub trait Session: Send {
    /// Returns the messages to send back, which may be none.
    fn handle(&mut self, message: &Message) -> Vec<Message>;
}

/// Serves one already-accepted session until the peer closes it or `stop` is set.
pub fn serve_session(
    handler: &Arc<dyn Handler>,
    stream: &mut TcpStream,
    stop: &Arc<AtomicBool>,
) -> io::Result<()> {
    stream.set_read_timeout(Some(READ_TIMEOUT))?;
    stream.set_nodelay(true)?;
    SockRef::from(&*stream).set_tcp_keepalive(
        &TcpKeepalive::new()
            .with_time(KEEPALIVE_AFTER)
            .with_interval(KEEPALIVE_INTERVAL),
    )?;
    let peer = stream
        .peer_addr()
        .map_or_else(|_| "?".to_owned(), |a| a.to_string());
    tracing::debug!(%peer, "player connected to the database server");

    let Some(mut session) = handler.open_ready() else {
        // RBX safety policy: close unanswered before any greeting/setup when
        // no negotiated identity exists. Vendor refusal timing is unproved.
        return Ok(());
    };
    let mut pending: Vec<u8> = Vec::with_capacity(4096);
    let mut chunk = [0_u8; 4096];
    // Both sides open with the same five bytes before any message (measured);
    // ours goes out as soon as the player's has arrived.
    let mut greeted = false;

    while !stop.load(Ordering::Relaxed) {
        match stream.read(&mut chunk) {
            Ok(0) => {
                tracing::debug!(%peer, "player closed its database session");
                return Ok(());
            }
            Ok(len) => {
                tracing::trace!(%peer, len, "database bytes received");
                pending.extend_from_slice(chunk.get(..len).unwrap_or(&[]));
            }
            Err(error) if is_timeout(&error) => continue,
            Err(error) => {
                // A keepalive that went unanswered ends here too, as a
                // timed-out or reset connection.
                return Err(error);
            }
        }

        // A buffer that keeps growing without yielding a message means the
        // peer is not speaking this protocol; drop it rather than grow forever.
        if pending.len() > MAX_PENDING {
            tracing::warn!(%peer, pending = pending.len(), "no message in the bytes received; not this protocol, dropped");
            return Ok(());
        }

        if !greeted {
            if pending.len() < GREETING.len() {
                continue;
            }
            if !pending.starts_with(GREETING) {
                // Not a player; say nothing rather than guess.
                tracing::warn!(%peer, first = %hex(pending.get(..GREETING.len()).unwrap_or(&[])), "not the database greeting; dropped");
                return Ok(());
            }
            pending.drain(..GREETING.len());
            stream.write_all(GREETING)?;
            greeted = true;
            tracing::debug!(%peer, "database greeting exchanged");
        }

        let (messages, used) = Message::decode_all(&pending);
        pending.drain(..used);
        if !pending.is_empty() {
            tracing::trace!(%peer, pending = pending.len(), "partial message held for the next read");
        }
        for message in messages {
            tracing::trace!(
                %peer,
                tx = message.transaction,
                kind = %kind::name(message.kind),
                args = %describe(&message),
                "database request"
            );
            let replies = session.handle(&message);
            if let Some(stage) = LoadStage::of(&message, &replies) {
                tracing::debug!(
                    %peer,
                    tx = message.transaction,
                    request = %kind::name(message.kind),
                    track = ?stage.track,
                    replies = replies.len(),
                    reply = %stage.reply,
                    second_argument = ?stage.second_argument,
                    blob_bytes = stage.blob_bytes,
                    "track load request answered"
                );
            }
            tracing::trace!(%peer, tx = message.transaction, replies = replies.len(), "database reply");
            for reply in &replies {
                let bytes = reply.encode();
                tracing::trace!(
                    %peer,
                    tx = reply.transaction,
                    kind = %kind::name(reply.kind),
                    args = %describe(reply),
                    len = bytes.len(),
                    "database message sent"
                );
                stream.write_all(&bytes)?;
            }
        }
    }
    tracing::debug!(%peer, "database session stopped with the server");
    Ok(())
}

/// Requests a player makes between choosing a track and finishing its load:
/// the track's information, artwork, waveforms, grid, VBR and analysis tags,
/// cues, and the delivery notice. A load that stalls on `NOW LOADING...`
/// (#677) stops after one of these.
const LOAD_REQUESTS: [u16; 15] = [
    kind::METADATA,
    kind::TRACK_INFO,
    kind::ARTWORK,
    kind::CONTENT_ARTWORK,
    kind::WAVEFORM_PREVIEW,
    kind::WAVEFORM_DETAIL,
    kind::BEAT_GRID,
    kind::VBR,
    kind::ANLZ_TAG,
    kind::ANLZ_TAG_2EX,
    kind::LEGACY_CUES,
    kind::EXTENDED_CUES,
    kind::HOT_CUE_BANK,
    kind::HOT_CUE_BANK_CUES,
    kind::DELIVERY_INFO,
];

/// What became of one track-load request, as numbers only. It carries no
/// path, title or other text from the request or the reply, so a debug log
/// can be attached to a report.
#[derive(Debug, Default, PartialEq, Eq)]
struct LoadStage {
    /// The track id, the request's second argument when it is a number.
    track: Option<u32>,
    /// The first reply's kind, named.
    reply: String,
    /// The first reply's second argument: the status of a binary reply
    /// (`0x32` is a refusal) or the row count of a menu header.
    second_argument: Option<u32>,
    /// Bytes in every blob of every reply; zero for a refused analysis.
    blob_bytes: usize,
}

impl LoadStage {
    fn of(request: &Message, replies: &[Message]) -> Option<Self> {
        if !LOAD_REQUESTS.contains(&request.kind) {
            return None;
        }
        let number = |message: &Message, index: usize| match message.arguments.get(index) {
            Some(crate::Argument::Number(n)) => Some(*n),
            _ => None,
        };
        Some(Self {
            track: number(request, 1),
            reply: replies
                .first()
                .map_or_else(|| "none".to_owned(), |reply| kind::name(reply.kind)),
            second_argument: replies.first().and_then(|reply| number(reply, 1)),
            blob_bytes: replies
                .iter()
                .flat_map(|reply| &reply.arguments)
                .map(|argument| match argument {
                    crate::Argument::Blob(bytes) => bytes.len(),
                    _ => 0,
                })
                .sum(),
        })
    }
}

/// A message's arguments, one after another, for a log line.
fn describe(message: &Message) -> String {
    let parts: Vec<String> = message
        .arguments
        .iter()
        .map(crate::Argument::describe)
        .collect();
    format!("[{}]", parts.join(", "))
}

/// Bytes as hex pairs, for a log line.
fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_timeout(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

fn is_disconnect(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::UnexpectedEof
    )
}

/// The port-query service and the database server, both listening.
#[derive(Debug)]
pub struct Bound {
    stop: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
    query: SocketAddr,
    database: SocketAddr,
}

impl Bound {
    /// Binds both listeners and starts accepting.
    ///
    /// Ports are arguments so a test can use ephemeral loopback ports: 12523
    /// belongs to rekordbox whenever it is running.
    pub fn start(
        handler: Arc<dyn Handler>,
        address: IpAddr,
        query_port: u16,
        database_port: u16,
    ) -> io::Result<Self> {
        let query_listener = TcpListener::bind(SocketAddr::new(address, query_port))?;
        let database_listener = TcpListener::bind(SocketAddr::new(address, database_port))?;
        query_listener.set_nonblocking(true)?;
        database_listener.set_nonblocking(true)?;
        let (query, database) = (
            query_listener.local_addr()?,
            database_listener.local_addr()?,
        );
        tracing::debug!(%query, %database, "database server bound");

        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::with_capacity(2);

        // The port-query service: read the fixed request, answer with the port.
        {
            let stop = Arc::clone(&stop);
            let port = database.port();
            let gate = Arc::clone(&handler);
            threads.push(std::thread::spawn(move || {
                accept_loop(&query_listener, &stop, move |stream| {
                    if !gate.serving() {
                        // rekordbox has no listener at all before its link is
                        // up; the nearest thing here is a silent close.
                        tracing::debug!("port query before the link is up; closed unanswered");
                        return Ok(());
                    }
                    answer_port_query(stream, port)
                });
            }));
        }
        {
            let stop = Arc::clone(&stop);
            let inner = Arc::clone(&stop);
            threads.push(std::thread::spawn(move || {
                accept_loop(&database_listener, &stop, move |stream| {
                    serve_session(&handler, stream, &inner)
                });
            }));
        }

        Ok(Self {
            stop,
            threads,
            query,
            database,
        })
    }

    pub const fn query_address(&self) -> SocketAddr {
        self.query
    }

    pub const fn database_address(&self) -> SocketAddr {
        self.database
    }

    /// Stops accepting and waits for the accept loops, which closes both
    /// listeners. Needs nothing from the network: the loops poll for the
    /// stop, so this returns even when the address they are bound to is
    /// gone. Sessions already open end on their next read timeout.
    pub fn shutdown(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for thread in self.threads.drain(..) {
            drop(thread.join());
        }
        tracing::debug!("database server stopped");
    }
}

/// Dropped without [`Bound::shutdown`], the loops still see the stop within
/// one poll and close the listeners; only the wait is skipped.
impl Drop for Bound {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn accept_loop<F>(listener: &TcpListener, stop: &Arc<AtomicBool>, session: F)
where
    F: Fn(&mut TcpStream) -> io::Result<()> + Send + Clone + 'static,
{
    while !stop.load(Ordering::Relaxed) {
        let (mut stream, peer) = match listener.accept() {
            Ok(accepted) => accepted,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(ACCEPT_POLL);
                continue;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                tracing::warn!(%error, "accept failed on the database server");
                // Not a spin: an error that repeats (out of descriptors)
                // would otherwise hold a core until it clears.
                std::thread::sleep(ACCEPT_POLL);
                continue;
            }
        };
        if stop.load(Ordering::Relaxed) {
            return;
        }
        // The listener is non-blocking, and on macOS and Windows an accepted
        // stream inherits that; a session reads with a timeout instead.
        if let Err(error) = stream.set_nonblocking(false) {
            tracing::warn!(%peer, %error, "accepted connection could not be made blocking; dropped");
            continue;
        }
        tracing::trace!(%peer, "connection accepted");
        let session = session.clone();
        // One thread per player. A link network has at most a handful, and a
        // slow session must not stall the others.
        drop(std::thread::spawn(move || {
            if let Err(error) = session(&mut stream) {
                if is_disconnect(&error) {
                    tracing::debug!(%peer, %error, "peer ended its database session");
                } else {
                    tracing::warn!(%peer, %error, "database session failed");
                }
            }
        }));
    }
}

/// Reads the fixed port-query request and answers with a two-byte port.
fn answer_port_query(stream: &mut TcpStream, port: u16) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let peer = stream
        .peer_addr()
        .map_or_else(|_| "?".to_owned(), |a| a.to_string());
    let mut request = vec![0_u8; PORT_QUERY_REQUEST.len()];
    stream.read_exact(&mut request)?;
    if request != PORT_QUERY_REQUEST {
        // Not the request we know; say nothing rather than guess.
        tracing::warn!(%peer, request = %hex(&request), "not the port query; unanswered");
        return Ok(());
    }
    tracing::debug!(%peer, port, "port query answered");
    stream.write_all(&port.to_be_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{menu_header, Argument};

    #[test]
    fn a_refused_analysis_is_recorded_with_its_status_and_no_bytes() {
        let request = Message::new(7, kind::WAVEFORM_DETAIL, vec![Argument::Number(0x0101), Argument::Number(42)]);
        let reply = Message::new(
            7,
            0x4702,
            vec![Argument::Number(0x2904), Argument::Number(0x32), Argument::Number(0), Argument::Blob(Vec::new())],
        );
        let stage = LoadStage::of(&request, &[reply]).unwrap_or_default();
        assert_eq!(stage.track, Some(42));
        assert_eq!(stage.second_argument, Some(0x32));
        assert_eq!(stage.blob_bytes, 0);
    }

    #[test]
    fn an_answered_analysis_counts_its_bytes() {
        let request = Message::new(8, kind::BEAT_GRID, vec![Argument::Number(1), Argument::Number(9)]);
        let reply = Message::new(
            8,
            0x4702,
            vec![Argument::Number(0x2204), Argument::Number(0), Argument::Number(3), Argument::Blob(vec![1, 2, 3])],
        );
        let stage = LoadStage::of(&request, &[reply]).unwrap_or_default();
        assert_eq!((stage.second_argument, stage.blob_bytes), (Some(0), 3));
    }

    #[test]
    fn a_menu_reply_reports_its_row_count_and_a_missing_reply_is_named() {
        let request = Message::new(9, kind::TRACK_INFO, vec![Argument::Number(1), Argument::Number(5)]);
        let stage = LoadStage::of(&request, &[menu_header(9, u32::from(kind::TRACK_INFO), 7)]).unwrap_or_default();
        assert_eq!(stage.second_argument, Some(7));
        let silent = LoadStage::of(&request, &[]).unwrap_or_default();
        assert_eq!((silent.reply.as_str(), silent.second_argument), ("none", None));
    }

    #[test]
    fn a_legacy_cue_read_is_a_load_request_with_its_track_captured() {
        let request = Message::new(3, kind::LEGACY_CUES, vec![Argument::Number(1), Argument::Number(77)]);
        let stage = LoadStage::of(&request, &[]).expect("legacy cue read is a load request");
        assert_eq!(stage.track, Some(77));
    }

    #[test]
    fn browsing_requests_and_text_are_not_part_of_a_load_record() {
        let browse = Message::new(1, kind::ROOT_MENU, vec![Argument::Number(1)]);
        assert_eq!(LoadStage::of(&browse, &[]), None);
        let request = Message::new(2, kind::TRACK_INFO, vec![Argument::Number(1), Argument::String("/Music/private.mp3".into())]);
        let reply = Message::new(2, 0x4702, vec![Argument::String("/Music/private.mp3".into())]);
        let stage = LoadStage::of(&request, &[reply]).unwrap_or_default();
        assert!(!format!("{stage:?}").contains("private"));
    }
}
