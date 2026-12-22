use std::{
    error::Error,
    io::{ErrorKind, Read, Write},
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream},
    thread,
    time::{Duration, Instant},
};

use audio_engine::{FrameDuration, MAX_REMOTE_PEERS, PcmEngine, ReceiveDelay};

use crate::link::{Link, relay_sdp};

pub(crate) const MAX_MEMBERS: usize = MAX_REMOTE_PEERS + 1;
const JOIN_TIMEOUT: Duration = Duration::from_secs(120);
const SETUP_TIMEOUT: Duration = Duration::from_secs(15);
const HELLO: [u8; 4] = *b"DRM2";

pub(crate) struct RoomSettings {
    pub(crate) members: usize,
    pub(crate) frame: FrameDuration,
    pub(crate) seconds: u16,
}

impl RoomSettings {
    pub(crate) fn validate(&self) -> Result<(), Box<dyn Error>> {
        if !(2..=MAX_MEMBERS).contains(&self.members) || !(1..=3_600).contains(&self.seconds) {
            return Err("a LAN room needs 2–5 members and a duration of 1–3600 seconds".into());
        }
        Ok(())
    }
}

struct Connection {
    member: usize,
    link: Link,
    active: bool,
    invalid_packets: u64,
}

impl Connection {
    fn new(member: usize, link: Link) -> Self {
        Self {
            member,
            link,
            active: true,
            invalid_packets: 0,
        }
    }

    fn record_failure(&mut self, error: Box<dyn Error>) {
        eprintln!("Member {} disconnected: {error}", self.member + 1);
        self.active = false;
    }
}

pub(crate) struct Room {
    pub(crate) settings: RoomSettings,
    pub(crate) engine: PcmEngine,
    pub(crate) member: usize,
    peers: Vec<Connection>,
}

impl Room {
    pub(crate) fn host(
        listener: TcpListener,
        settings: RoomSettings,
    ) -> Result<Self, Box<dyn Error>> {
        settings.validate()?;
        let SocketAddr::V4(address) = listener.local_addr()? else {
            return Err("use a private IPv4 address for the LAN room".into());
        };
        let local = *address.ip();
        require_lan(local)?;
        listener.set_nonblocking(true)?;
        println!("Waiting for {} guests on {address}", settings.members - 1);

        let mut roster = vec![local];
        let mut signals = Vec::with_capacity(settings.members - 1);
        let deadline = Instant::now() + JOIN_TIMEOUT;
        while roster.len() < settings.members {
            if Instant::now() >= deadline {
                return Err("the room did not fill within 120 seconds".into());
            }
            match listener.accept() {
                Ok((mut signal, SocketAddr::V4(peer))) if require_lan(*peer.ip()).is_ok() => {
                    signal.set_nonblocking(false)?;
                    set_tcp_timeout(&signal, Duration::from_secs(2))?;
                    let mut hello = [0; HELLO.len()];
                    if signal.read_exact(&mut hello).is_ok() && hello == HELLO {
                        set_tcp_timeout(&signal, SETUP_TIMEOUT)?;
                        signals.push(signal);
                        roster.push(*peer.ip());
                        println!("Room members {}/{}", roster.len(), settings.members);
                    }
                }
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error.into()),
            }
        }
        drop(listener);

        let frame_samples = settings.frame.samples() as u8;
        for (index, signal) in signals.iter_mut().enumerate() {
            write_roster(signal, index + 1, &settings, &roster)?;
        }

        let mut peers = Vec::with_capacity(signals.len());
        for (index, signal) in signals.iter_mut().enumerate() {
            let member = index + 1;
            let link = Link::connect(signal, local, roster[member], true, frame_samples)?;
            peers.push(Connection::new(member, link));
        }
        // Guests process their peers in member order. Each pair completes its
        // SDP exchange before either signaling stream is used for another pair.
        for left in 0..signals.len() {
            for right in left + 1..signals.len() {
                let (before, after) = signals.split_at_mut(right);
                relay_sdp(&mut before[left], &mut after[0], frame_samples)?;
            }
        }

        let mut room = Self::new(settings, peers, 1)?;
        room.wait_for_links()?;
        for signal in &mut signals {
            read_marker(signal, b'R')?;
        }
        for signal in &mut signals {
            signal.write_all(b"G")?;
        }
        Ok(room)
    }

    pub(crate) fn join(local: Ipv4Addr, host: SocketAddrV4) -> Result<Self, Box<dyn Error>> {
        require_lan(local)?;
        require_lan(*host.ip())?;
        let mut signal = TcpStream::connect_timeout(&host.into(), Duration::from_secs(5))?;
        if signal.local_addr()?.ip() != local {
            return Err("use the local IPv4 address on the host's network".into());
        }
        set_tcp_timeout(&signal, JOIN_TIMEOUT + SETUP_TIMEOUT)?;
        signal.write_all(&HELLO)?;
        let (member, settings, roster) = read_roster(&mut signal)?;
        if roster[0] != *host.ip() || roster[member] != local {
            return Err(
                "the LAN room saw a different IP; use the local IPv4 address on the host's network"
                    .into(),
            );
        }
        set_tcp_timeout(&signal, SETUP_TIMEOUT)?;

        let mut peers = Vec::with_capacity(settings.members - 1);
        for (other, remote) in roster.into_iter().enumerate() {
            if other != member {
                let offerer = member < other;
                let link = Link::connect(
                    &mut signal,
                    local,
                    remote,
                    offerer,
                    settings.frame.samples() as u8,
                )?;
                peers.push(Connection::new(other, link));
            }
        }
        let mut room = Self::new(settings, peers, member + 1)?;
        room.wait_for_links()?;
        signal.write_all(b"R")?;
        read_marker(&mut signal, b'G')?;
        Ok(room)
    }

    fn new(
        settings: RoomSettings,
        peers: Vec<Connection>,
        member: usize,
    ) -> Result<Self, Box<dyn Error>> {
        let mut engine = PcmEngine::new_adaptive(settings.frame, 4)?;
        for slot in 0..peers.len() {
            engine.set_connected(slot, true)?;
        }
        Ok(Self {
            settings,
            engine,
            member,
            peers,
        })
    }

    fn wait_for_links(&mut self) -> Result<(), Box<dyn Error>> {
        let deadline = Instant::now() + SETUP_TIMEOUT;
        loop {
            for peer in &mut self.peers {
                peer.link.pump()?;
            }
            if self.peers.iter().all(|peer| peer.link.ready()) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("the full P2P mesh did not open within 15 seconds".into());
            }
            thread::sleep(Duration::from_micros(250));
        }
    }

    pub(crate) fn receive(&mut self) -> usize {
        let mut received = 0;
        for (slot, peer) in self
            .peers
            .iter_mut()
            .enumerate()
            .filter(|(_, peer)| peer.active)
        {
            if let Err(error) = peer.link.pump() {
                peer.record_failure(error);
                continue;
            }
            while let Some(packet) = peer.link.receive() {
                match self.engine.receive(slot, &packet) {
                    Ok(_) => received += 1,
                    Err(_) => peer.invalid_packets += 1,
                }
            }
        }
        received
    }

    pub(crate) fn capture(&mut self, samples: &[i16]) {
        self.engine.capture(samples, |packet| {
            for peer in self.peers.iter_mut().filter(|peer| peer.active) {
                if let Err(error) = peer.link.send(packet) {
                    peer.record_failure(error);
                }
            }
        });
    }

    pub(crate) fn report(&self) {
        for (slot, peer) in self.peers.iter().enumerate() {
            if let Some(stats) = self.engine.stats(slot) {
                let mode = match self.engine.receive_delay(slot) {
                    Some(ReceiveDelay::Automatic) => "auto",
                    _ => "manual",
                };
                let rtt = peer.link.rtt.map_or_else(
                    || "pending".to_owned(),
                    |rtt| format!("{:.2} ms", rtt.as_secs_f64() * 1000.0),
                );
                println!(
                    "Member {}: network RTT {}, local receive buffer {:.2} ms ({mode}), sent {}, send drops {}, invalid {}, played {}, late {}, dropouts {}, drift {} ppm.",
                    peer.member + 1,
                    rtt,
                    f64::from(stats.target_delay_quanta) * 1.25,
                    peer.link.sent,
                    peer.link.send_dropped,
                    peer.invalid_packets,
                    stats.played_frames,
                    stats.late_packets,
                    stats.dropouts,
                    stats.drift_ppm,
                );
            }
        }
    }

    pub(crate) fn slot(&self, member: usize) -> Option<usize> {
        self.peers.iter().position(|peer| peer.member + 1 == member)
    }
}

pub(crate) fn require_lan(ip: Ipv4Addr) -> Result<(), Box<dyn Error>> {
    if ip.is_loopback() || ip.is_private() {
        Ok(())
    } else {
        Err("use private IPv4 or loopback addresses for this LAN test".into())
    }
}

fn set_tcp_timeout(socket: &TcpStream, read: Duration) -> std::io::Result<()> {
    socket.set_nodelay(true)?;
    socket.set_read_timeout(Some(read))?;
    socket.set_write_timeout(Some(SETUP_TIMEOUT))
}

fn write_roster(
    socket: &mut TcpStream,
    member: usize,
    settings: &RoomSettings,
    roster: &[Ipv4Addr],
) -> std::io::Result<()> {
    let mut message = vec![
        member as u8,
        settings.members as u8,
        settings.frame.samples() as u8,
    ];
    message.extend(settings.seconds.to_be_bytes());
    for ip in roster {
        message.extend(ip.octets());
    }
    socket.write_all(&message)
}

fn read_roster(
    socket: &mut TcpStream,
) -> Result<(usize, RoomSettings, Vec<Ipv4Addr>), Box<dyn Error>> {
    let mut header = [0; 5];
    socket.read_exact(&mut header)?;
    let member = usize::from(header[0]);
    let frame = match usize::from(header[2]) {
        samples if samples == FrameDuration::Ms1_25.samples() => FrameDuration::Ms1_25,
        samples if samples == FrameDuration::Ms2_5.samples() => FrameDuration::Ms2_5,
        _ => return Err("the LAN room announced an unsupported frame duration".into()),
    };
    let settings = RoomSettings {
        members: usize::from(header[1]),
        frame,
        seconds: u16::from_be_bytes([header[3], header[4]]),
    };
    settings.validate()?;
    if !(1..settings.members).contains(&member) {
        return Err("the LAN room assigned an invalid member number".into());
    }
    let mut roster = Vec::with_capacity(settings.members);
    for _ in 0..settings.members {
        let mut address = [0; 4];
        socket.read_exact(&mut address)?;
        let ip = Ipv4Addr::from(address);
        require_lan(ip)?;
        roster.push(ip);
    }
    Ok((member, settings, roster))
}

fn read_marker(socket: &mut TcpStream, expected: u8) -> Result<(), Box<dyn Error>> {
    let mut marker = [0];
    socket.read_exact(&mut marker)?;
    if marker != [expected] {
        return Err("unexpected LAN room start message".into());
    }
    Ok(())
}
