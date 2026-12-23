use std::{
    collections::VecDeque,
    error::Error,
    io::{ErrorKind, Read, Write},
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream, UdpSocket},
    time::{Duration, Instant},
};

use audio_engine::MAX_PACKET_BYTES;
use str0m::{
    Candidate, Event, Input, Output, Rtc,
    change::{SdpAnswer, SdpOffer},
    channel::{ChannelConfig, ChannelId, Reliability},
    net::{Protocol, Receive},
};

// Keep the negotiated channel label compatible with existing clients.
const LABEL: &str = "dasrum-pcm-v1";
const MAX_SDP_BYTES: usize = 16_384;
const MAX_RECEIVED: usize = 32;

pub(crate) struct Link {
    rtc: Rtc,
    udp: UdpSocket,
    local: SocketAddr,
    remote_ip: Ipv4Addr,
    channel: Option<ChannelId>,
    timeout: Instant,
    incoming: VecDeque<Vec<u8>>,
    pub(crate) sent: u64,
    pub(crate) send_dropped: u64,
    pub(crate) rtt: Option<Duration>,
}

impl Link {
    pub(crate) fn connect(
        signal: &mut TcpStream,
        local_ip: Ipv4Addr,
        remote_ip: Ipv4Addr,
        offerer: bool,
        frame_samples: u8,
    ) -> Result<Self, Box<dyn Error>> {
        let udp = UdpSocket::bind(SocketAddrV4::new(local_ip, 0))?;
        udp.set_nonblocking(true)?;
        let local = udp.local_addr()?;
        let now = Instant::now();
        let mut rtc = Rtc::builder()
            .set_stats_interval(Some(Duration::from_secs(1)))
            .build(now);
        rtc.add_local_candidate(Candidate::host(local, "udp")?);

        if offerer {
            let mut change = rtc.sdp_api();
            change.add_channel_with_config(ChannelConfig {
                label: LABEL.to_owned(),
                ordered: false,
                reliability: Reliability::MaxRetransmits { retransmits: 0 },
                ..ChannelConfig::default()
            });
            let (offer, pending) = change.apply().ok_or("could not create SDP offer")?;
            write_sdp(signal, frame_samples, &offer.to_sdp_string())?;
            let answer = SdpAnswer::from_sdp_string(&read_sdp(signal, frame_samples)?)?;
            rtc.sdp_api().accept_answer(pending, answer)?;
        } else {
            let offer = SdpOffer::from_sdp_string(&read_sdp(signal, frame_samples)?)?;
            let answer = rtc.sdp_api().accept_offer(offer)?;
            write_sdp(signal, frame_samples, &answer.to_sdp_string())?;
        }

        let mut link = Self {
            rtc,
            udp,
            local,
            remote_ip,
            channel: None,
            timeout: now,
            incoming: VecDeque::with_capacity(MAX_RECEIVED),
            sent: 0,
            send_dropped: 0,
            rtt: None,
        };
        link.drain()?;
        Ok(link)
    }

    pub(crate) fn ready(&self) -> bool {
        self.channel.is_some()
    }

    pub(crate) fn receive(&mut self) -> Option<Vec<u8>> {
        self.incoming.pop_front()
    }

    pub(crate) fn send(&mut self, packet: &[u8]) -> Result<(), Box<dyn Error>> {
        let Some(mut channel) = self.channel.and_then(|id| self.rtc.channel(id)) else {
            return Err("audio DataChannel is closed".into());
        };
        // Prevent an unbounded queue of stale audio behind WebRTC congestion control.
        if channel.buffered_amount() >= packet.len() * 2 {
            self.send_dropped += 1;
            return Ok(());
        }
        if !channel.write(true, packet)? {
            self.send_dropped += 1;
        } else {
            self.sent += 1;
        }
        self.drain()
    }

    pub(crate) fn pump(&mut self) -> Result<(), Box<dyn Error>> {
        let mut buffer = [0; 2_048];
        for _ in 0..32 {
            match self.udp.recv_from(&mut buffer) {
                Ok((count, source)) if source.ip() == self.remote_ip => {
                    if let Ok(receive) =
                        Receive::new(Protocol::Udp, source, self.local, &buffer[..count])
                    {
                        let input = Input::Receive(Instant::now(), receive);
                        if self.rtc.accepts(&input) {
                            self.rtc.handle_input(input)?;
                            self.drain()?;
                        }
                    }
                }
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => return Err(error.into()),
            }
        }
        let now = Instant::now();
        if now >= self.timeout {
            self.rtc.handle_input(Input::Timeout(now))?;
            self.drain()?;
        }
        Ok(())
    }

    fn drain(&mut self) -> Result<(), Box<dyn Error>> {
        loop {
            match self.rtc.poll_output()? {
                Output::Timeout(timeout) => {
                    self.timeout = timeout;
                    return Ok(());
                }
                Output::Transmit(packet) => {
                    if packet.destination.ip() == self.remote_ip {
                        match self.udp.send_to(&packet.contents, packet.destination) {
                            Ok(_) => {}
                            Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                            Err(error) => return Err(error.into()),
                        }
                    }
                }
                Output::Event(Event::ChannelOpen(id, label)) if label == LABEL => {
                    self.channel = Some(id);
                }
                Output::Event(Event::ChannelClose(id)) if Some(id) == self.channel => {
                    return Err("peer closed the audio channel".into());
                }
                Output::Event(Event::PeerStats(stats)) => {
                    self.rtt = stats
                        .selected_candidate_pair
                        .and_then(|pair| pair.current_round_trip_time);
                }
                Output::Event(Event::ChannelData(packet))
                    if Some(packet.id) == self.channel
                        && packet.binary
                        && packet.data.len() <= MAX_PACKET_BYTES =>
                {
                    if self.incoming.len() == MAX_RECEIVED {
                        self.incoming.pop_front();
                    }
                    self.incoming.push_back(packet.data);
                }
                Output::Event(_) => {}
            }
        }
    }
}

pub(crate) fn relay_sdp(
    offerer: &mut TcpStream,
    answerer: &mut TcpStream,
    frame_samples: u8,
) -> Result<(), Box<dyn Error>> {
    let offer = read_sdp(offerer, frame_samples)?;
    write_sdp(answerer, frame_samples, &offer)?;
    let answer = read_sdp(answerer, frame_samples)?;
    write_sdp(offerer, frame_samples, &answer)
}

fn write_sdp(socket: &mut TcpStream, frame_samples: u8, sdp: &str) -> Result<(), Box<dyn Error>> {
    if sdp.len() > MAX_SDP_BYTES {
        return Err("SDP exceeds the signaling limit".into());
    }
    socket.write_all(b"DR1")?;
    socket.write_all(&[frame_samples])?;
    socket.write_all(&(sdp.len() as u16).to_be_bytes())?;
    socket.write_all(sdp.as_bytes())?;
    Ok(())
}

fn read_sdp(socket: &mut TcpStream, frame_samples: u8) -> Result<String, Box<dyn Error>> {
    let mut header = [0; 6];
    socket.read_exact(&mut header)?;
    if &header[..3] != b"DR1" || header[3] != frame_samples {
        return Err("LAN peer protocol or PCM frame duration differs".into());
    }
    let length = u16::from_be_bytes([header[4], header[5]]) as usize;
    if length > MAX_SDP_BYTES {
        return Err("SDP exceeds the signaling limit".into());
    }
    let mut sdp = vec![0; length];
    socket.read_exact(&mut sdp)?;
    Ok(String::from_utf8(sdp)?)
}
