//! Deterministic all-to-all simulation. One clock drives capture, delivery, and playout.

use std::{cmp::Reverse, collections::BinaryHeap, env, error::Error, process::ExitCode};

use audio_engine::{
    FrameDuration, MAX_PACKET_BYTES, MAX_REMOTE_PEERS, PCM_RATE, PcmEngine, QUANTUM_SAMPLES,
};

const PARTICIPANTS: usize = MAX_REMOTE_PEERS + 1;
const SECONDS: u64 = 30;
const TICKS_PER_SECOND: u64 = PCM_RATE as u64 / QUANTUM_SAMPLES as u64;
const QUANTUM_MS: f64 = 1_000.0 / TICKS_PER_SECOND as f64;

#[derive(Clone, Copy)]
enum Scenario {
    Clean,
    Jitter,
    JitterAndLoss,
}

impl Scenario {
    fn label(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Jitter => "jitter",
            Self::JitterAndLoss => "jitter+loss",
        }
    }

    fn delivery_delay(self, sent_at: u64, source: usize, destination: usize) -> Option<u64> {
        let link = (source * PARTICIPANTS + destination) as u64;
        let phase = sent_at + link * 7;
        // Both modes see the same link conditions at a given send time.
        if sent_at < TICKS_PER_SECOND / 10 {
            return Some(1 + link % 3);
        }
        if matches!(self, Self::JitterAndLoss) && phase.is_multiple_of(1_073) {
            return None;
        }
        let jitter = match self {
            Self::Clean => 0,
            _ if phase % 563 < 5 => 6,
            _ if phase.is_multiple_of(29) => 3,
            _ => 0,
        };
        Some(1 + link % 3 + jitter)
    }
}

#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct Delivery {
    at: u64,
    destination: usize,
    slot: usize,
    length: usize,
    bytes: [u8; MAX_PACKET_BYTES],
}

fn slot(source: usize, destination: usize) -> usize {
    source - usize::from(source > destination)
}

fn simulate(
    duration: FrameDuration,
    delay: u8,
    scenario: Scenario,
    adaptive: bool,
) -> Result<(), Box<dyn Error>> {
    let mut engines = Vec::with_capacity(PARTICIPANTS);
    for _ in 0..PARTICIPANTS {
        let mut engine = if adaptive {
            PcmEngine::new_adaptive(duration, delay)?
        } else {
            PcmEngine::new(duration, delay)?
        };
        for slot in 0..MAX_REMOTE_PEERS {
            engine.set_connected(slot, true)?;
        }
        engines.push(engine);
    }

    let frame_ticks = (duration.samples() / QUANTUM_SAMPLES) as u64;
    let mut in_flight = BinaryHeap::<Reverse<Delivery>>::new();
    let mut latency = Vec::new();
    let mut network_drops = 0;
    let mut sent_packets = 0;
    for tick in 0..SECONDS * TICKS_PER_SECOND {
        for (source, engine) in engines.iter_mut().enumerate() {
            let input = [100 * (source as i16 + 1); QUANTUM_SAMPLES];
            engine.capture(&input, |packet| {
                let sent_at = tick + 1;
                for destination in (0..PARTICIPANTS).filter(|&destination| destination != source) {
                    sent_packets += 1;
                    let Some(network_ticks) = scenario.delivery_delay(sent_at, source, destination)
                    else {
                        network_drops += 1;
                        continue;
                    };
                    let mut bytes = [0; MAX_PACKET_BYTES];
                    bytes[..packet.len()].copy_from_slice(packet);
                    in_flight.push(Reverse(Delivery {
                        at: sent_at + network_ticks,
                        destination,
                        slot: slot(source, destination),
                        length: packet.len(),
                        bytes,
                    }));
                }
            });
        }

        while in_flight.peek().is_some_and(|item| item.0.at <= tick) {
            let Some(Reverse(delivery)) = in_flight.pop() else {
                break;
            };
            engines[delivery.destination]
                .receive(delivery.slot, &delivery.bytes[..delivery.length])?;
        }

        for engine in &mut engines {
            for timing in engine
                .render(&mut [0; QUANTUM_SAMPLES])
                .into_iter()
                .flatten()
            {
                latency.push(timing.output_sample - timing.source_sample);
            }
        }
    }

    let stats = engines
        .iter()
        .flat_map(|engine| (0..MAX_REMOTE_PEERS).filter_map(|slot| engine.stats(slot)));
    let (dropouts, concealed, late) = stats.fold((0, 0, 0), |(dropouts, concealed, late), peer| {
        (
            dropouts + peer.dropouts,
            concealed + peer.concealed_samples,
            late + peer.late_packets,
        )
    });
    latency.sort_unstable();
    let percentile = |percent: usize| {
        latency
            .get((latency.len() * percent).div_ceil(100).saturating_sub(1))
            .map_or_else(
                || "n/a".to_owned(),
                |&samples| format!("{:.2}", milliseconds(samples)),
            )
    };
    println!(
        "{:<12} {:>5.2} {:>7} {:>7} {:>8} {:>11.2} {:>8} {:>7} {:>9}",
        scenario.label(),
        frame_ticks as f64 * QUANTUM_MS,
        percentile(50),
        percentile(95),
        dropouts,
        milliseconds(concealed),
        late,
        network_drops,
        sent_packets / SECONDS,
    );
    Ok(())
}

fn milliseconds(samples: u64) -> f64 {
    samples as f64 * 1_000.0 / f64::from(PCM_RATE)
}

fn run() -> Result<(), Box<dyn Error>> {
    const USAGE: &str = "Usage: pcm-compare [both|1.25|2.5] [receive-buffer-ms] [fixed|adaptive]";
    let mut arguments = env::args().skip(1);
    let selected = arguments.next();
    let durations: &[FrameDuration] = match selected.as_deref() {
        None | Some("both") => &[FrameDuration::Ms1_25, FrameDuration::Ms2_5],
        Some("1.25") => &[FrameDuration::Ms1_25],
        Some("2.5") => &[FrameDuration::Ms2_5],
        Some("-h" | "--help") => {
            println!("{USAGE}\nDefault: both modes, 5 ms receive buffer.");
            return Ok(());
        }
        Some(_) => return Err(USAGE.into()),
    };
    let buffer_ms = arguments
        .next()
        .map_or(Ok(5.0), |value| value.parse::<f64>())?;
    let delay = buffer_ms / QUANTUM_MS;
    let adaptive = match arguments.next().as_deref() {
        None | Some("fixed") => false,
        Some("adaptive") => true,
        Some(_) => return Err(USAGE.into()),
    };
    if arguments.next().is_some()
        || !(1.0..=24.0).contains(&delay)
        || delay.fract() != 0.0
        || durations
            .iter()
            .any(|mode| (mode.samples() / QUANTUM_SAMPLES) as f64 > delay)
    {
        return Err(format!(
            "{USAGE}\nUse a multiple of 1.25 ms between the frame duration and 30 ms."
        )
        .into());
    }

    println!(
        "SIMULATED: {PARTICIPANTS}-way mesh, {SECONDS}s per run, {buffer_ms} ms starting buffer, {}.",
        if adaptive { "adaptive" } else { "fixed" }
    );
    println!("p50/p95 cover played frames and exclude device and transport stack overhead.");
    println!("Dropouts are missing-frame runs. Concealed time and packet counts sum all 20 links.");
    println!(
        "{:<12} {:>5} {:>7} {:>7} {:>8} {:>11} {:>8} {:>7} {:>9}",
        "Network", "Frame", "p50 ms", "p95 ms", "Dropouts", "Conceal ms", "Late", "Lost", "Pkts/s"
    );
    for scenario in [Scenario::Clean, Scenario::Jitter, Scenario::JitterAndLoss] {
        for &duration in durations {
            simulate(duration, delay as u8, scenario, adaptive)?;
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    if let Err(error) = run() {
        eprintln!("{error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
