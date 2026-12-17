//! Link export: the library served to players over Pro DJ Link, the way
//! rekordbox serves it.
//!
//! Three servers and a beacon, all measured against rekordbox 7.2.11 and a
//! CDJ-3000 (`docs/pre-release/design-notes/link-export-capture.md`) and
//! built to rekordbox's own join and file service as read out of its
//! binary (`docs/pre-release/rekordbox/link-export-internals.md`): the
//! join and the keep-alive and status packets that put us on the network
//! as `rekordbox` (`join`, `beacon`), the database server a player browses
//! (`rbl-dbserver`, fed by `catalog`), and the NFS server it reads the
//! audio file from (`rbl-nfs`, fed by `files`). `blobs` builds the
//! analysis replies out of the ANLZ files. [`LinkExport::start`] binds all
//! of it; nothing is announced or served until the join hears a player and
//! settles a number; dropping it unbinds.
//!
//! The player's side of the protocol comes from
//! [alphatheta-connect](https://github.com/chrisle/alphatheta-connect-rs):
//! interface discovery, and the status packet that says what a player has
//! loaded. Its remote-database and NFS clients are what the integration
//! tests browse this server with — an implementation that was written
//! against real players, not against this crate.

pub mod beacon;
mod interface_mode;
pub mod blobs;
pub mod catalog;
pub mod files;
pub mod join;
pub mod watch;

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use rbl_dbserver::session::CatalogHandler;
use rbl_index::Library;

pub use beacon::{LinkState, Player};
pub use catalog::{IndexCatalog, KeyNotation, KeyOrder, Played, Source};
pub use rbl_dbserver::catalog::{ArtistRole, Edit, HotCueColour, PlayerCue, RootCategory, Sort, TrackColumn};
pub use rbl_prolink::DeviceType;
pub use watch::Watcher;

/// Reports a generic unsupported database request from a player. Arguments are
/// transaction ID, request kind, and player number.
pub type UnsupportedCommandReporter = Arc<dyn Fn(u32, u16, u8) + Send + Sync>;

/// The ports rekordbox uses, which a player expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ports {
    pub announce: u16,
    pub status: u16,
    /// The port-query service. Fixed: a player asks here first.
    pub query: u16,
    /// The database server. rekordbox picks an ephemeral one per session.
    pub database: u16,
    /// rekordbox's portmap: 50111, not the privileged 111.
    pub portmap: u16,
    /// mountd; ephemeral on rekordbox.
    pub mount: u16,
    pub nfs: u16,
}

impl Ports {
    /// rekordbox's own.
    pub const REKORDBOX: Self = Self {
        announce: rbl_prolink::PORT_ANNOUNCE,
        status: rbl_prolink::PORT_STATUS,
        query: rbl_dbserver::PORT_QUERY,
        database: 0,
        portmap: rbl_nfs::REKORDBOX_PORTMAP_PORT,
        mount: 0,
        nfs: rbl_nfs::NFS_PORT,
    };

    /// Every port ephemeral, for tests on loopback.
    pub const EPHEMERAL: Self = Self {
        announce: 0,
        status: 0,
        query: 0,
        database: 0,
        portmap: 0,
        mount: 0,
        nfs: 0,
    };
}

/// A network interface link export can run on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interface {
    /// The OS name: `en0`, `Ethernet 2`.
    pub name: String,
    pub address: Ipv4Addr,
    pub netmask: Ipv4Addr,
    pub mac: [u8; 6],
}

impl Interface {
    /// The subnet's directed broadcast, which is where the beacons go.
    pub fn broadcast(&self) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.address) | !u32::from(self.netmask))
    }

    /// Loopback, for tests: no MAC, no other hosts.
    pub fn loopback() -> Self {
        Self {
            name: "lo0".to_owned(),
            address: Ipv4Addr::LOCALHOST,
            netmask: Ipv4Addr::new(255, 0, 0, 0),
            mac: [0; 6],
        }
    }
}

/// The interface the OS would send to `peer` from, out of `interfaces`:
/// with two interfaces on the players' subnet, the one its routing table
/// prefers for them. `None` when no route reaches `peer` or the address it
/// picks is none of theirs.
///
/// Asked of a socket, which connecting tells the local address it would
/// use; connecting a UDP socket sends nothing.
pub fn interface_toward(interfaces: &[Interface], peer: Ipv4Addr) -> Option<Interface> {
    let socket = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((peer, rbl_prolink::PORT_STATUS)).ok()?;
    let IpAddr::V4(local) = socket.local_addr().ok()?.ip() else {
        return None;
    };
    interfaces.iter().find(|i| i.address == local).cloned()
}

/// The interfaces a link network could be on: every IPv4 one that is not
/// loopback, in the order the OS lists them.
pub fn interfaces() -> Vec<Interface> {
    link_candidates(alphatheta_connect::utils::network_interfaces())
}

/// Which of the discovered adapters a link network could be on: everything
/// but loopback. Link-local (169.254.x.x) addresses stay: that is where a
/// player's USB LINK adapter sits when nothing hands it a lease.
fn link_candidates(found: Vec<alphatheta_connect::utils::InterfaceInfo>) -> Vec<Interface> {
    found
        .into_iter()
        .filter(|i| !i.internal)
        .map(|i| Interface {
            name: i.name,
            address: i.address,
            netmask: i.netmask,
            mac: i.mac,
        })
        .collect()
}

#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    #[error("{0}")]
    Bind(String),
    #[error("the library has not loaded")]
    NoLibrary,
}

/// What the app shows about a running link session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub interface: Interface,
    pub database_port: u16,
    pub players: Vec<Player>,
    /// Our tempo-master state: whether we are master and at what BPM.
    pub master: beacon::MasterState,
    /// Where the join is: waiting for a player, probing, up as a number,
    /// or down and why.
    pub link: LinkState,
    /// The players that have mounted the library, by address: the ones a
    /// track can be sent to.
    pub mounted: Vec<Ipv4Addr>,
}

/// A running link export: the beacon and both servers, bound.
pub struct LinkExport {
    interface: Interface,
    beacon: beacon::Beacon,
    database: rbl_dbserver::net::Bound,
    files: rbl_nfs::net::Bound,
    catalog: Arc<IndexCatalog>,
}

struct Facts {
    source: Arc<dyn Source>,
}

impl beacon::LibraryFacts for Facts {
    fn track_count(&self) -> u32 {
        self.source
            .library()
            .map_or(0, |l| u32::try_from(l.len()).unwrap_or(u32::MAX))
    }
    fn playlist_count(&self) -> u32 {
        self.source.library().map_or(0, |l| {
            u32::try_from(l.playlists().len()).unwrap_or(u32::MAX)
        })
    }
    fn device_settings(&self) -> rbl_prolink::DeviceSettings {
        self.source.device_settings()
    }
}

impl LinkExport {
    /// Binds every port and starts serving `source`'s library on `interface`.
    ///
    /// The database and file servers listen only on the selected interface.
    /// LINK discovery still binds on every address and is interface-pinned,
    /// because macOS and Linux do not deliver broadcasts to a socket bound
    /// directly to one address.
    pub fn start(
        source: Arc<dyn Source>,
        interface: Interface,
        ports: Ports,
    ) -> Result<Self, LinkError> {
        Self::start_with_unsupported_command_reporter(source, interface, ports, None, Played::default(), None)
    }

    /// Starts Link Export and optionally observes generic unsupported database
    /// requests without making the protocol layer depend on telemetry.
    /// Players are told only this session's played tracks; every mark it
    /// sets or clears is copied into `colour`, which the caller keeps so the
    /// window's colouring outlives the session as rekordbox's does.
    pub fn start_with_unsupported_command_reporter(
        source: Arc<dyn Source>,
        interface: Interface,
        ports: Ports,
        unsupported_command_reporter: Option<UnsupportedCommandReporter>,
        colour: Played,
        export_name: Option<&str>,
    ) -> Result<Self, LinkError> {
        Self::start_with_peer_ports(
            source,
            interface,
            ports,
            unsupported_command_reporter,
            colour,
            export_name,
            (rbl_prolink::PORT_STATUS, rbl_prolink::PORT_BEAT),
        )
    }

    fn start_with_peer_ports(
        source: Arc<dyn Source>,
        interface: Interface,
        ports: Ports,
        unsupported_command_reporter: Option<UnsupportedCommandReporter>,
        colour: Played,
        export_name: Option<&str>,
        (player_port, beat_port): (u16, u16),
    ) -> Result<Self, LinkError> {
        let library = source.library().ok_or(LinkError::NoLibrary)?;
        let catalog = Arc::new(IndexCatalog::new(Arc::clone(&source), Played::default()).with_colour(colour));
        let export_name = export_name
            .and_then(|name| name.split('\0').next())
            .map(str::trim)
            .filter(|name| !name.is_empty());

        // Bound first, as rekordbox binds its link stack at launch; but the
        // beacon's join decides when they serve. Its device number, `0`
        // until settled, is what the database server answers with and what
        // opens the port query and the export list to players — rekordbox
        // adds its exports and starts its database server on link-up.
        let beacon = beacon::Beacon::start(
            beacon::BeaconConfig {
                interface: (!interface.address.is_loopback()).then(|| interface.name.clone()),
                address: interface.address,
                netmask: interface.netmask,
                broadcast: interface.broadcast(),
                mac: interface.mac,
                mode: interface_mode::selected(interface.mac),
                announce_port: ports.announce,
                status_port: ports.status,
                player_port,
                beat_port,
                computer_name: export_name.map_or_else(computer_name, str::to_owned),
                export_name: export_name.map(str::to_owned),
            },
            Arc::new(Facts { source }),
        )
        .map_err(|e| LinkError::Bind(explain(&e, "UDP", ports.announce)))?;
        let number = beacon.number_cell();

        let mut handler = CatalogHandler::new(catalog.clone()).with_device(Arc::clone(&number));
        if let Some(reporter) = unsupported_command_reporter {
            handler = handler.with_unsupported_command_reporter(reporter);
        }
        let handler: Arc<dyn rbl_dbserver::net::Handler> = Arc::new(handler);
        let listen_on = service_bind_address(&interface);
        // A later bind failing stops what is already bound before the error
        // goes back, so the ports are free for the very next try rather than
        // once the dropped servers' threads get round to it (#348).
        let database =
            match rbl_dbserver::net::Bound::start(handler, listen_on, ports.query, ports.database) {
                Ok(database) => database,
                Err(e) => {
                    beacon.stop();
                    return Err(LinkError::Bind(explain(&e, "TCP", ports.query)));
                }
            };
        // The mount EXPORT reply must offer the export to the player's subnet,
        // which rekordbox names as its own `<ip>/<netmask>`; without it a CDJ
        // mounts nothing. Loopback tests have no meaningful subnet, so skip it.
        let export_host = (!interface.address.is_loopback())
            .then(|| format!("{}/{}", interface.address, interface.netmask));
        let files = match rbl_nfs::net::Bound::start(
            files::exports(&library),
            listen_on,
            ports.portmap,
            ports.mount,
            ports.nfs,
            export_host,
            Some(number),
        ) {
            Ok(files) => files,
            Err(e) => {
                database.shutdown();
                beacon.stop();
                return Err(LinkError::Bind(explain(&e, "UDP", ports.portmap)));
            }
        };

        tracing::info!(
            interface = %interface.name,
            address = %interface.address,
            database = %database.database_address(),
            nfs = %files.nfs_address(),
            "link export started"
        );
        Ok(Self {
            interface,
            beacon,
            database,
            files,
            catalog,
        })
    }

    /// The beacon's announce and status ports, as bound.
    pub fn beacon_ports(&self) -> (u16, u16) {
        (self.beacon.announce_port(), self.beacon.status_port())
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            interface: self.interface.clone(),
            database_port: self.database.database_address().port(),
            players: self.beacon.players(),
            master: self.beacon.master_state(),
            link: self.beacon.link_state(),
            mounted: self.files.mounted_hosts(),
        }
    }

    /// Where the join is.
    pub fn link_state(&self) -> LinkState {
        self.beacon.link_state()
    }

    /// Become the network's tempo master, or resign.
    pub fn set_master(&self, on: bool) {
        self.beacon.set_master(on);
    }

    /// Nudge the master tempo by `delta_x100` (rekordbox's −/+ is ±100).
    pub fn nudge_master(&self, delta_x100: i32) {
        self.beacon.nudge_master(delta_x100);
    }

    /// Take the tempo of whichever player is currently master as our master
    /// tempo (rekordbox's ⟳ "take the master's tempo" button); does nothing
    /// when no player is master.
    pub fn take_master_tempo(&self) -> bool {
        match self.beacon.current_player_tempo() {
            Some(bpm) => {
                self.beacon.set_master_bpm(bpm);
                true
            }
            None => false,
        }
    }

    /// The port-query service, for a client.
    pub fn query_address(&self) -> std::net::SocketAddr {
        self.database.query_address()
    }

    /// The database server, for a client that skips the port query.
    pub fn database_address(&self) -> std::net::SocketAddr {
        self.database.database_address()
    }

    /// Portmap, for a client.
    pub fn portmap_address(&self) -> std::net::SocketAddr {
        self.files.portmap_address()
    }

    /// Refresh file paths from the same library snapshot used by the catalog.
    pub fn refresh_file_exports(&self, library: &Library) {
        self.files.refresh_exports(files::exports(library));
    }

    /// After the library's analysis files change: the next request reads
    /// them again rather than serving what was parsed before.
    pub fn analysis_changed(&self) {
        self.catalog.forget_analysis();
    }

    /// Refresh the completed track and exact-file sharers, retaining other previews.
    pub fn analysis_changed_for(&self, track: u64, file: &std::path::Path) {
        self.catalog.forget_analysis_for(track, file);
    }

    /// Tells a CDJ to load a specific track from our library.
    ///
    /// Refused until the player has mounted the export, as rekordbox refuses
    /// a drag to a player (`NG mnt not complete`): a load command to a
    /// player with nothing mounted is a command it cannot follow.
    pub fn load_track(&self, player_number: u8, track_id: u32) -> std::io::Result<()> {
        let address = self
            .beacon
            .players()
            .into_iter()
            .find(|p| p.number == player_number)
            .map(|p| p.address);
        if let Some(address) = address {
            if !self.files.is_mounted(address) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotConnected,
                    format!("player {player_number} has not mounted the library yet"),
                ));
            }
        }
        self.beacon.load_track(player_number, track_id)
    }

    /// Unbinds everything and waits for the threads. Every part stops on a
    /// flag it polls, so this needs nothing from the network and returns
    /// even after the interface has lost its address.
    pub fn stop(self) {
        self.beacon.stop();
        self.database.shutdown();
        self.files.shutdown();
        tracing::info!("link export stopped");
    }
}

/// The library services are unicast: bind them to the address advertised to
/// players, rather than exposing them on the host's unrelated interfaces.
fn service_bind_address(interface: &Interface) -> IpAddr {
    IpAddr::V4(interface.address)
}

/// A fixed library, for tests and tools.
pub struct StaticSource {
    pub library: Arc<Library>,
    pub share_root: std::path::PathBuf,
}

impl Source for StaticSource {
    fn library(&self) -> Option<Arc<Library>> {
        Some(Arc::clone(&self.library))
    }
    fn share_root(&self) -> std::path::PathBuf {
        self.share_root.clone()
    }
    fn details(&self, _id: &str) -> Option<rbl_db::details::TrackDetails> {
        None
    }
}

/// Why a port could not be bound, in words worth showing.
fn explain(error: &std::io::Error, protocol: &str, port: u16) -> String {
    match error.kind() {
        std::io::ErrorKind::AddrInUse => {
            format!("{protocol} port {port} is already in use — usually by rekordbox itself. Quit it to turn LINK on.")
        }
        std::io::ErrorKind::PermissionDenied => {
            format!("Not allowed to bind {protocol} port {port}.")
        }
        _ => format!("Could not bind {protocol} port {port}: {error}"),
    }
}

/// This computer's name, for the identity reply a player asks for. Windows
/// hands it out in the environment; elsewhere `hostname` does, trimmed of any
/// domain. Falls back to `rekordbox` — the reply's presence is what a player
/// waits on, not the exact name.
fn computer_name() -> String {
    if let Ok(name) = std::env::var("COMPUTERNAME") {
        if !name.is_empty() {
            return name;
        }
    }
    if let Ok(output) = std::process::Command::new("hostname").output() {
        if let Ok(name) = String::from_utf8(output.stdout) {
            let name = name.trim().split('.').next().unwrap_or("").trim();
            if !name.is_empty() {
                return name.to_owned();
            }
        }
    }
    rbl_prolink::REKORDBOX_NAME.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NotationSource(KeyNotation);

    impl Source for NotationSource {
        fn library(&self) -> Option<Arc<Library>> {
            None
        }

        fn key_notation(&self) -> KeyNotation {
            self.0
        }

        fn share_root(&self) -> std::path::PathBuf {
            std::path::PathBuf::new()
        }

        fn details(&self, _id: &str) -> Option<rbl_db::details::TrackDetails> {
            None
        }
    }

    fn found(
        name: &str,
        address: Ipv4Addr,
        internal: bool,
    ) -> alphatheta_connect::utils::InterfaceInfo {
        alphatheta_connect::utils::InterfaceInfo {
            name: name.into(),
            address,
            netmask: if address.is_link_local() {
                Ipv4Addr::new(255, 255, 0, 0)
            } else {
                Ipv4Addr::new(255, 255, 255, 0)
            },
            mac: [0, 1, 2, 3, 4, 5],
            internal,
        }
    }

    #[test]
    fn link_candidates_keep_link_local_and_ordinary_adapters_but_not_loopback() {
        let candidates = link_candidates(vec![
            found("Loopback", Ipv4Addr::LOCALHOST, true),
            found("Ethernet", Ipv4Addr::new(192, 168, 1, 10), false),
            found("Ethernet 2", Ipv4Addr::new(169, 254, 210, 13), false),
        ]);

        let names: Vec<_> = candidates.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["Ethernet", "Ethernet 2"]);
        let link_local = &candidates[1];
        assert_eq!(link_local.address, Ipv4Addr::new(169, 254, 210, 13));
        assert_eq!(link_local.netmask, Ipv4Addr::new(255, 255, 0, 0));
        assert_eq!(link_local.broadcast(), Ipv4Addr::new(169, 254, 255, 255));
    }

    #[test]
    fn library_services_bind_to_the_selected_interface_address() {
        let interface = Interface {
            name: "link0".into(),
            address: Ipv4Addr::new(192, 168, 22, 7),
            netmask: Ipv4Addr::new(255, 255, 255, 0),
            mac: [0; 6],
        };

        assert_eq!(
            service_bind_address(&interface),
            IpAddr::V4(interface.address)
        );
    }

    #[test]
    fn link_device_settings_follow_the_catalog_key_notation() {
        for (notation, display) in [
            (KeyNotation::Classic, rbl_prolink::KeyDisplay::Classic),
            (
                KeyNotation::Alphanumeric,
                rbl_prolink::KeyDisplay::Alphanumeric,
            ),
        ] {
            let facts = Facts {
                source: Arc::new(NotationSource(notation)),
            };

            assert_eq!(
                beacon::LibraryFacts::device_settings(&facts).key_display,
                display
            );
        }
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn new_link_sessions_report_the_configured_name_and_automatic_name_after_reset() {
        use std::net::UdpSocket;
        use std::time::{Duration, Instant};

        let fixture = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(fixture.path(), rbl_db::fixture::Shape {
            tracks: 0, playlists: 0, tracks_per_playlist: 0, history_sessions: 0, start_usn: 1000,
        }).unwrap();
        let share_root = location.share_root.clone();
        let db = rbl_db::Library::open(location, rbl_db::OpenMode::ReadOnly).unwrap();
        let (library, _) = rbl_index::load(&db).unwrap();
        let source: Arc<dyn Source> = Arc::new(StaticSource { library: Arc::new(library), share_root });
        let keep_alive = "5173707431576d4a4f4c060043444a2d333030300000000000000000000000000103003601012497ed0b4043c0a80198030000000164";
        let keep_alive: Vec<_> = keep_alive.as_bytes().chunks_exact(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect();
        let mut identity_query = [0; 36];
        identity_query[..10].copy_from_slice(&rbl_prolink::MAGIC);
        identity_query[10] = rbl_prolink::DEVICE_IDENTITY_QUERY_KIND;
        identity_query[11..19].copy_from_slice(b"CDJ-3000");

        for (setting, expected) in [(Some("  Test session 🎧  "), "Test session 🎧".to_owned()), (None, computer_name())] {
            let player = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let peer_port = player.local_addr().unwrap().port();
            player.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let link = LinkExport::start_with_peer_ports(
                Arc::clone(&source), Interface::loopback(), Ports::EPHEMERAL, None, Played::default(),
                setting, (peer_port, peer_port),
            ).unwrap();
            let (announce, status) = link.beacon_ports();
            player.send_to(&keep_alive, (Ipv4Addr::LOCALHOST, announce)).unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !matches!(link.link_state(), LinkState::Up { .. }) {
                assert!(Instant::now() < deadline, "LINK did not join: {:?}", link.link_state());
                std::thread::sleep(Duration::from_millis(50));
            }
            player.send_to(&identity_query, (Ipv4Addr::LOCALHOST, status)).unwrap();
            let mut packet = [0; 512];
            let deadline = Instant::now() + Duration::from_secs(3);
            let identity = loop {
                let (length, from) = player.recv_from(&mut packet).unwrap();
                if from.port() == status && rbl_prolink::packet_kind(&packet[..length]) == Ok(0x11) {
                    break &packet[..length];
                }
                assert!(Instant::now() < deadline, "LINK did not answer the identity request");
            };
            assert_eq!(identity.len(), rbl_prolink::CONNECT_IDENTITY_LEN);
            let units: Vec<_> = identity[40..].chunks_exact(2)
                .map(|unit| u16::from_be_bytes([unit[0], unit[1]]))
                .take_while(|unit| *unit != 0)
                .collect();
            let expected = expected.chars().scan(rbl_prolink::CONNECT_IDENTITY_NAME_UNITS, |left, ch| {
                *left = left.checked_sub(ch.len_utf16())?;
                Some(ch)
            }).collect::<String>();
            assert_eq!(String::from_utf16(&units).unwrap(), expected);

            let mut media_query = [0; rbl_prolink::MEDIA_QUERY_LEN];
            media_query[..10].copy_from_slice(&rbl_prolink::MAGIC);
            media_query[10] = 0x05;
            media_query[11..19].copy_from_slice(b"CDJ-3000");
            media_query[0x24..0x28].copy_from_slice(&Ipv4Addr::LOCALHOST.octets());
            media_query[0x2b] = link.beacon.number().unwrap();
            media_query[0x2f] = rbl_prolink::SLOT_REKORDBOX_LEGACY;
            player.send_to(&media_query, (Ipv4Addr::LOCALHOST, status)).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            let media = loop {
                let (length, from) = player.recv_from(&mut packet).unwrap();
                if from.port() == status && rbl_prolink::packet_kind(&packet[..length]) == Ok(0x06) {
                    break &packet[..length];
                }
                assert!(Instant::now() < deadline, "LINK did not answer the media query");
            };
            let label: Vec<_> = media[0x2c..0x6c].chunks_exact(2)
                .map(|unit| u16::from_be_bytes([unit[0], unit[1]]))
                .take_while(|unit| *unit != 0)
                .collect();
            let expected_label = setting.map_or(rbl_prolink::REKORDBOX_NAME, str::trim);
            assert_eq!(String::from_utf16(&label).unwrap(), expected_label);
            link.stop();
        }
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn media_counts_keep_the_real_library_above_the_sixteen_bit_boundary() {
        struct Indexed(Arc<Library>);
        impl Source for Indexed {
            fn library(&self) -> Option<Arc<Library>> { Some(Arc::clone(&self.0)) }
            fn share_root(&self) -> std::path::PathBuf { std::path::PathBuf::new() }
            fn details(&self, _: &str) -> Option<rbl_db::details::TrackDetails> { None }
        }
        let dir = tempfile::tempdir().unwrap();
        let location = rbl_db::fixture::build(dir.path(), rbl_db::fixture::Shape {
            tracks: 0, playlists: 0, tracks_per_playlist: 0, history_sessions: 0, start_usn: 1000,
        }).unwrap();
        let db = rbl_db::Library::open(location, rbl_db::OpenMode::ReadWrite).unwrap();
        // Populate one transaction rather than fsync each fixture row. These
        // are real disposable schema rows; no installed library or audio.
        db.connection().execute_batch(
            "BEGIN;
             WITH RECURSIVE n(id) AS (SELECT 1 UNION ALL SELECT id+1 FROM n WHERE id<65536)
             INSERT INTO djmdContent (ID, Title, FolderPath, FileNameL, UUID, created_at, updated_at)
             SELECT CAST(id AS TEXT), 'Count fixture', '/fixture/count.mp3', 'count.mp3',
                    'fixture-track-' || id, '2026-11-24', '2026-11-24' FROM n;
             WITH RECURSIVE n(id) AS (SELECT 1 UNION ALL SELECT id+1 FROM n WHERE id<65536)
             INSERT INTO djmdPlaylist (ID, Seq, Name, Attribute, ParentID, UUID, created_at, updated_at)
             SELECT CAST(id AS TEXT), id, 'Count fixture', 0, 'root',
                    'fixture-playlist-' || id, '2026-11-24', '2026-11-24' FROM n;
             COMMIT;"
        ).unwrap();
        let (library, _) = rbl_index::load(&db).unwrap();
        assert_eq!(library.len(), 65_536);
        assert_eq!(library.playlists().len(), 65_536);
        let facts = Facts { source: Arc::new(Indexed(Arc::new(library))) };
        let bytes = rbl_prolink::MediaResponse {
            name: rbl_prolink::REKORDBOX_NAME.to_owned(), device_number: 17,
            slot: rbl_prolink::SLOT_REKORDBOX,
            tracks: beacon::LibraryFacts::track_count(&facts),
            playlists: beacon::LibraryFacts::playlist_count(&facts),
        }.encode();
        assert_eq!(u32::from_be_bytes(bytes[0xa4..0xa8].try_into().unwrap()), 65_536);
        assert_eq!(u32::from_be_bytes(bytes[0xac..0xb0].try_into().unwrap()), 65_536);
    }
}
