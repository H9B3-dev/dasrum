mod controls;
mod device;
mod link;
mod room;

use std::{
    env,
    error::Error,
    net::{Ipv4Addr, SocketAddrV4, TcpListener},
    process::ExitCode,
    sync::atomic::Ordering::Relaxed,
    thread,
    time::{Duration, Instant},
};

use audio_engine::{FrameDuration, QUANTUM_SAMPLES};
use device::{AudioDevices, DeviceWorker, OUTPUT_CAPACITY};
use room::{MAX_MEMBERS, Room, RoomSettings, require_lan};

const USAGE: &str = "\
audio-lan host LOCAL_IP:PORT [members] [1.25|2.5] [seconds] [device-frames]
audio-lan join LOCAL_IP HOST_IP:PORT [device-frames]
audio-lan probe
audio-lan devices";

const QUANTUM_DURATION: Duration = Duration::from_micros(1_250);
const MAX_CATCH_UP_QUANTA: usize = 4;

struct QuantumClock(Instant);

impl QuantumClock {
    fn take_due(&mut self, now: Instant) -> usize {
        let Some(late) = now.checked_duration_since(self.0) else {
            return 0;
        };
        let due = 1 + late.as_micros() / QUANTUM_DURATION.as_micros();
        let limit = MAX_CATCH_UP_QUANTA as u128;
        if due > limit {
            self.0 = now + QUANTUM_DURATION;
            MAX_CATCH_UP_QUANTA
        } else {
            self.0 += QUANTUM_DURATION * due as u32;
            due as usize
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        None | Some("--help" | "-h") => {
            println!("{USAGE}");
            Ok(())
        }
        Some("probe") if args.len() == 0 => probe(),
        Some("devices") if args.len() == 0 => AudioDevices::new(None).list(),
        Some("host") => {
            let local: SocketAddrV4 = args.next().ok_or(USAGE)?.parse()?;
            require_lan(*local.ip())?;
            let members = args.next().map_or(Ok(MAX_MEMBERS), |value| value.parse())?;
            let frame = match args.next().as_deref() {
                None | Some("2.5") => FrameDuration::Ms2_5,
                Some("1.25") => FrameDuration::Ms1_25,
                _ => return Err(USAGE.into()),
            };
            let seconds = args.next().map_or(Ok(30), |value| value.parse())?;
            let settings = RoomSettings {
                members,
                frame,
                seconds,
            };
            settings.validate()?;
            let quantum = device_frames(args)?;
            let room = Room::host(TcpListener::bind(local)?, settings)?;
            play(quantum, room)
        }
        Some("join") => {
            let local: Ipv4Addr = args.next().ok_or(USAGE)?.parse()?;
            let host: SocketAddrV4 = args.next().ok_or(USAGE)?.parse()?;
            require_lan(local)?;
            require_lan(*host.ip())?;
            play(device_frames(args)?, Room::join(local, host)?)
        }
        _ => Err(USAGE.into()),
    }
}

fn device_frames(
    mut args: impl ExactSizeIterator<Item = String>,
) -> Result<Option<u32>, Box<dyn Error>> {
    let frames = args.next().map(|value| value.parse()).transpose()?;
    if args.len() > 0 || frames == Some(0) {
        return Err(USAGE.into());
    }
    Ok(frames)
}

fn probe() -> Result<(), Box<dyn Error>> {
    let mut devices = AudioDevices::new(None);
    devices.refresh();
    let input = devices.input.ok_or("no usable default input device")?;
    let output = devices.output.ok_or("no usable default output device")?;
    thread::sleep(Duration::from_millis(100));
    if input.stats.failed.load(Relaxed) || output.stats.failed.load(Relaxed) {
        return Err("audio device reported a stream failure".into());
    }
    let captured = input.queue.as_ref().map_or(0, |queue| queue.slots());
    let period = output.stats.period.load(Relaxed);
    if captured == 0 || !output.stats.started.load(Relaxed) {
        return Err(
            "did not receive both input and output callbacks during the device probe".into(),
        );
    }
    println!(
        "Device callbacks started. Received {captured} microphone samples; output period {period} samples."
    );
    Ok(())
}

fn play(quantum: Option<u32>, mut room: Room) -> Result<(), Box<dyn Error>> {
    let mut audio = DeviceWorker::spawn(quantum)?;
    let commands = controls::commands();
    let seconds = room.settings.seconds;
    println!(
        "{}-person P2P room connected as member {}. Use headphones. Measuring for {seconds} seconds. Type help for audio controls.",
        room.settings.members, room.member
    );
    let start = Instant::now();
    let deadline = start + Duration::from_secs(u64::from(seconds));
    let mut capture_clock = QuantumClock(start);
    let mut render_clock = QuantumClock(start);
    let mut input = [0; QUANTUM_SAMPLES * MAX_CATCH_UP_QUANTA];
    let silence = [0; QUANTUM_SAMPLES * MAX_CATCH_UP_QUANTA];
    let mut output = [[0; 2]; QUANTUM_SAMPLES];
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        audio.poll();
        for command in commands.try_iter().take(4) {
            if let Err(error) = controls::apply(&mut room, &audio, &command) {
                eprintln!("Audio control: {error}");
            }
        }
        room.receive();
        let capture_due = capture_clock.take_due(now);
        if let Some(device) = &mut audio.input
            && !device.stats.failed.load(Relaxed)
        {
            let (captured, _) = device.queue.pop_partial_slice(&mut input);
            room.capture(captured);
        } else if capture_due != 0 {
            room.capture(&silence[..capture_due * QUANTUM_SAMPLES]);
        }

        let render_due = render_clock.take_due(now);
        if let Some(device) = &mut audio.output
            && !device.stats.failed.load(Relaxed)
        {
            let last_period = device.stats.last_period.load(Relaxed);
            if last_period > OUTPUT_CAPACITY {
                device.stats.failed.store(true, Relaxed);
                eprintln!("Output callback exceeds the queue. Select a smaller device buffer.");
                continue;
            }
            let target =
                (last_period.max(device.initial_period) + QUANTUM_SAMPLES * 2).min(OUTPUT_CAPACITY);
            // Feeding the entire next device callback at once advances the
            // receive clock in bursts and creates premature packet deadlines.
            let low_queue = OUTPUT_CAPACITY - device.queue.slots() < QUANTUM_SAMPLES;
            for _ in 0..render_due.max(usize::from(low_queue)) {
                let available = device.queue.slots();
                if available < QUANTUM_SAMPLES || OUTPUT_CAPACITY - available >= target {
                    break;
                }
                room.engine.render_stereo(&mut output);
                let (_, remaining) = device.queue.push_partial_slice(&output);
                debug_assert!(remaining.is_empty());
            }
        } else {
            for _ in 0..render_due {
                room.engine.render_stereo(&mut output);
            }
        }
        thread::sleep(Duration::from_micros(250));
    }

    room.report();
    if let Some(device) = audio.input {
        println!(
            "Capture drops {} samples.",
            device.stats.missed.load(Relaxed)
        );
    }
    if let Some(device) = audio.output {
        println!(
            "Output underruns {} frames, largest callback {} frames.",
            device.stats.missed.load(Relaxed),
            device.stats.period.load(Relaxed)
        );
    }
    Ok(())
}

fn main() -> ExitCode {
    // Initializing the WebRTC session requires more stack space than the
    // Windows executable's default main thread provides in debug builds.
    match thread::Builder::new()
        .name("dasrum-audio".into())
        .stack_size(4 * 1024 * 1024)
        .spawn(|| run().map_err(|error| error.to_string()))
    {
        Ok(worker) => match worker.join() {
            Ok(Ok(())) => ExitCode::SUCCESS,
            Ok(Err(error)) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
            Err(_) => ExitCode::FAILURE,
        },
        Err(error) => {
            eprintln!("Could not start the audio worker: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use audio_engine::MAX_REMOTE_PEERS;
    use std::net::SocketAddr;

    #[test]
    fn audio_clock_catches_up_without_unbounded_work_after_a_stall() {
        let start = Instant::now();
        let mut clock = QuantumClock(start);
        assert_eq!(clock.take_due(start), 1);
        assert_eq!(clock.take_due(start + QUANTUM_DURATION / 2), 0);
        assert_eq!(clock.take_due(start + QUANTUM_DURATION * 3), 3);
        let resumed = start + Duration::from_secs(1);
        assert_eq!(clock.take_due(resumed), MAX_CATCH_UP_QUANTA);
        assert_eq!(clock.take_due(resumed), 0);
        assert_eq!(clock.take_due(resumed + QUANTUM_DURATION), 1);
    }

    #[test]
    fn five_person_room_signals_and_mixes_both_pcm_frame_sizes() -> Result<(), Box<dyn Error>> {
        for frame in [FrameDuration::Ms1_25, FrameDuration::Ms2_5] {
            exchange_pcm(frame)?;
        }
        Ok(())
    }

    fn exchange_pcm(frame: FrameDuration) -> Result<(), Box<dyn Error>> {
        let ip = Ipv4Addr::LOCALHOST;
        let listener = TcpListener::bind(SocketAddrV4::new(ip, 0))?;
        let SocketAddr::V4(address) = listener.local_addr()? else {
            return Err("expected an IPv4 listener".into());
        };
        let settings = RoomSettings {
            members: MAX_MEMBERS,
            frame,
            seconds: 30,
        };
        let host = thread::spawn(move || {
            Room::host(listener, settings).map_err(|error| error.to_string())
        });
        let guests: Vec<_> = (0..MAX_REMOTE_PEERS)
            .map(|_| {
                thread::spawn(move || Room::join(ip, address).map_err(|error| error.to_string()))
            })
            .collect();

        let mut rooms = vec![host.join().map_err(|_| "room host thread panicked")??];
        for guest in guests {
            rooms.push(guest.join().map_err(|_| "room guest thread panicked")??);
        }
        for (source, room) in rooms.iter_mut().enumerate() {
            assert_eq!(room.settings.members, MAX_MEMBERS);
            assert_eq!(room.settings.frame, frame);
            assert_eq!(room.settings.seconds, 30);
            room.capture(&[tone(source); QUANTUM_SAMPLES * 2][..frame.samples()]);
        }

        let mut received = [0; MAX_MEMBERS];
        let deadline = Instant::now() + Duration::from_secs(5);
        while received.iter().any(|&packets| packets < MAX_REMOTE_PEERS)
            && Instant::now() < deadline
        {
            for (count, room) in received.iter_mut().zip(&mut rooms) {
                *count += room.receive();
            }
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(received, [MAX_REMOTE_PEERS; MAX_MEMBERS]);

        let sum: i16 = (0..MAX_MEMBERS).map(tone).sum();
        for (source, room) in rooms.iter_mut().enumerate() {
            let mut samples = [0; QUANTUM_SAMPLES];
            for _ in 0..4 {
                room.engine.render(&mut samples);
            }
            let played = room.engine.render(&mut samples);
            assert!(played.iter().all(Option::is_some));
            assert_eq!(samples, [sum - tone(source); QUANTUM_SAMPLES]);
        }
        Ok(())
    }

    fn tone(source: usize) -> i16 {
        (source as i16 + 1) * 200
    }
}
