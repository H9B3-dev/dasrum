use std::{
    error::Error,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

use audio_engine::{PCM_RATE, QUANTUM_SAMPLES, StereoSample};
use cpal::{
    BufferSize, Device, DeviceId, FromSample, Host, Sample, SampleFormat, SizedSample, Stream,
    StreamConfig, SupportedBufferSize, SupportedStreamConfig, SupportedStreamConfigRange,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use rtrb::{Consumer, Producer, RingBuffer};

pub(crate) const OUTPUT_CAPACITY: usize = 2_048;
const INPUT_CAPACITY: usize = 1_024;
const CALLBACK_BATCH_FRAMES: usize = QUANTUM_SAMPLES * 2;
const SCAN_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone, Copy)]
pub(crate) enum Direction {
    Input,
    Output,
}

#[derive(Default)]
pub(crate) struct StreamStats {
    pub(crate) missed: AtomicU64,
    pub(crate) period: AtomicUsize,
    pub(crate) last_period: AtomicUsize,
    pub(crate) failed: AtomicBool,
    pub(crate) started: AtomicBool,
}

pub(crate) struct Endpoint<Queue> {
    id: DeviceId,
    pub(crate) queue: Option<Queue>,
    pub(crate) stats: Arc<StreamStats>,
    initial_period: usize,
    _stream: Stream,
}

pub(crate) type Input = Endpoint<Consumer<i16>>;
pub(crate) type Output = Endpoint<Producer<StereoSample>>;

pub(crate) struct Port<Queue> {
    pub(crate) queue: Queue,
    pub(crate) stats: Arc<StreamStats>,
    pub(crate) initial_period: usize,
}

enum DeviceUpdate {
    Input(Option<Port<Consumer<i16>>>),
    Output(Option<Port<Producer<StereoSample>>>),
}

enum DeviceRequest {
    List,
    Select(Direction, String),
}

pub(crate) struct DeviceWorker {
    pub(crate) input: Option<Port<Consumer<i16>>>,
    pub(crate) output: Option<Port<Producer<StereoSample>>>,
    requests: SyncSender<DeviceRequest>,
    updates: Receiver<DeviceUpdate>,
    mute: Arc<AtomicBool>,
}

impl DeviceWorker {
    pub(crate) fn spawn(quantum: Option<u32>) -> std::io::Result<Self> {
        let (requests, commands) = mpsc::sync_channel(8);
        let (publish, updates) = mpsc::sync_channel(4);
        let mute = Arc::new(AtomicBool::new(false));
        let callback_mute = Arc::clone(&mute);
        thread::Builder::new()
            .name("dasrum-devices".into())
            .spawn(move || {
                let mut devices = AudioDevices::new(quantum);
                devices.output_muted = callback_mute;
                let mut next_scan = Instant::now();
                let mut input_open = false;
                let mut output_open = false;
                loop {
                    let now = Instant::now();
                    if now >= next_scan {
                        devices.refresh();
                        next_scan = now + SCAN_INTERVAL;
                    }
                    if let Some(update) = endpoint_update(devices.input.as_mut(), &mut input_open)
                        && publish.send(DeviceUpdate::Input(update)).is_err()
                    {
                        break;
                    }
                    if let Some(update) = endpoint_update(devices.output.as_mut(), &mut output_open)
                        && publish.send(DeviceUpdate::Output(update)).is_err()
                    {
                        break;
                    }
                    let result = match commands
                        .recv_timeout(next_scan.saturating_duration_since(Instant::now()))
                    {
                        Ok(DeviceRequest::List) => devices.list(),
                        Ok(DeviceRequest::Select(direction, name)) => {
                            devices.select(direction, &name)
                        }
                        Err(RecvTimeoutError::Timeout) => continue,
                        Err(RecvTimeoutError::Disconnected) => break,
                    };
                    if let Err(error) = result {
                        eprintln!("Audio device control: {error}");
                    }
                }
            })?;
        Ok(Self {
            input: None,
            output: None,
            requests,
            updates,
            mute,
        })
    }

    pub(crate) fn poll(&mut self) {
        for update in self.updates.try_iter().take(4) {
            match update {
                DeviceUpdate::Input(input) => self.input = input,
                DeviceUpdate::Output(output) => self.output = output,
            }
        }
    }

    pub(crate) fn list(&self) -> Result<(), Box<dyn Error>> {
        self.requests
            .try_send(DeviceRequest::List)
            .map_err(|error| error.to_string().into())
    }

    pub(crate) fn select(&self, direction: Direction, name: &str) -> Result<(), Box<dyn Error>> {
        self.requests
            .try_send(DeviceRequest::Select(direction, name.to_owned()))
            .map_err(|error| error.to_string().into())
    }

    pub(crate) fn set_output_muted(&self, muted: bool) {
        self.mute.store(muted, Relaxed);
    }
}

// Returning Some(None) closes a previously published port in the media loop.
fn endpoint_update<Queue>(
    endpoint: Option<&mut Endpoint<Queue>>,
    announced: &mut bool,
) -> Option<Option<Port<Queue>>> {
    match endpoint {
        Some(endpoint) => endpoint.queue.take().map(|queue| {
            *announced = true;
            Some(Port {
                queue,
                stats: Arc::clone(&endpoint.stats),
                initial_period: endpoint.initial_period,
            })
        }),
        None if std::mem::take(announced) => Some(None),
        None => None,
    }
}

pub(crate) struct AudioDevices {
    host: Host,
    quantum: Option<u32>,
    preferred_input: Option<DeviceId>,
    preferred_output: Option<DeviceId>,
    pub(crate) input: Option<Input>,
    pub(crate) output: Option<Output>,
    output_muted: Arc<AtomicBool>,
    inventory: Vec<(DeviceId, String)>,
}

impl AudioDevices {
    pub(crate) fn new(quantum: Option<u32>) -> Self {
        Self {
            host: cpal::default_host(),
            quantum,
            preferred_input: None,
            preferred_output: None,
            input: None,
            output: None,
            output_muted: Arc::default(),
            inventory: Vec::new(),
        }
    }

    pub(crate) fn refresh(&mut self) {
        match self.inventory() {
            Ok(found) if found != self.inventory => {
                if !self.inventory.is_empty() {
                    println!("Audio devices changed. Type devices to list them.");
                }
                self.inventory = found;
            }
            Ok(_) => {}
            Err(error) => eprintln!("Audio device scan: {error}"),
        }

        let input = self.resolve(Direction::Input, self.preferred_input.as_ref());
        let output = self.resolve(Direction::Output, self.preferred_output.as_ref());
        let quantum = self.quantum;
        refresh_endpoint(&mut self.input, input, |device, id| {
            open_input(device, id, quantum)
        });
        refresh_endpoint(&mut self.output, output, |device, id| {
            open_output(device, id, quantum, &self.output_muted)
        });
    }

    pub(crate) fn select(
        &mut self,
        direction: Direction,
        name: &str,
    ) -> Result<(), Box<dyn Error>> {
        let preferred = if name == "default" {
            None
        } else {
            Some(name.parse::<DeviceId>()?)
        };
        let device = self
            .resolve(direction, preferred.as_ref())
            .ok_or("selected audio device is unavailable")?;
        let id = device.id()?;
        match direction {
            Direction::Input => {
                if needs_switch(self.input.as_ref(), &id) {
                    self.input = Some(open_input(&device, id, self.quantum)?);
                }
                self.preferred_input = preferred;
            }
            Direction::Output => {
                if needs_switch(self.output.as_ref(), &id) {
                    self.output = Some(open_output(&device, id, self.quantum, &self.output_muted)?);
                }
                self.preferred_output = preferred;
            }
        }
        Ok(())
    }

    pub(crate) fn list(&self) -> Result<(), Box<dyn Error>> {
        let [inputs, outputs] = [
            describe_devices(self.host.input_devices()?),
            describe_devices(self.host.output_devices()?),
        ];
        for (label, list, active) in [
            (
                "Input",
                inputs,
                self.input.as_ref().map(|endpoint| &endpoint.id),
            ),
            (
                "Output",
                outputs,
                self.output.as_ref().map(|endpoint| &endpoint.id),
            ),
        ] {
            if list.is_empty() {
                println!("{label}: no devices");
            }
            for (id, name) in list {
                let active = if active == Some(&id) { " (active)" } else { "" };
                println!("{label}: {name}{active} [{id}]");
            }
        }
        Ok(())
    }

    fn inventory(&self) -> Result<Vec<(DeviceId, String)>, cpal::Error> {
        let mut devices = describe_devices(self.host.devices()?);
        devices.sort_by_cached_key(|(id, _)| id.to_string());
        Ok(devices)
    }

    fn resolve(&self, direction: Direction, preferred: Option<&DeviceId>) -> Option<Device> {
        if let Some(id) = preferred {
            return self.host.device_by_id(id);
        }
        match direction {
            Direction::Input => self.host.default_input_device(),
            Direction::Output => self.host.default_output_device(),
        }
    }
}

fn describe_devices(devices: impl Iterator<Item = Device>) -> Vec<(DeviceId, String)> {
    devices
        .filter_map(|device| Some((device.id().ok()?, device.to_string())))
        .collect()
}

fn needs_switch<Queue>(active: Option<&Endpoint<Queue>>, id: &DeviceId) -> bool {
    active.is_none_or(|endpoint| endpoint.id != *id || endpoint.stats.failed.load(Relaxed))
}

fn refresh_endpoint<Queue>(
    active: &mut Option<Endpoint<Queue>>,
    device: Option<Device>,
    open: impl FnOnce(&Device, DeviceId) -> Result<Endpoint<Queue>, Box<dyn Error>>,
) {
    let Some((device, id)) = device.and_then(|device| {
        let id = device.id().ok()?;
        Some((device, id))
    }) else {
        if active.take().is_some() {
            eprintln!("Audio device disconnected; waiting for the selected device.");
        }
        return;
    };
    if needs_switch(active.as_ref(), &id) {
        match open(&device, id) {
            Ok(endpoint) => *active = Some(endpoint),
            Err(error) => {
                if active
                    .as_ref()
                    .is_some_and(|endpoint| endpoint.stats.failed.load(Relaxed))
                {
                    *active = None;
                }
                eprintln!("Audio device {device}: {error}");
            }
        }
    }
}

fn open_input(
    device: &Device,
    id: DeviceId,
    quantum: Option<u32>,
) -> Result<Input, Box<dyn Error>> {
    let supported = at_48k(device.supported_input_configs()?, false)?;
    let config = stream_config(&supported, quantum)?;
    let stats = Arc::new(StreamStats::default());
    let (tx, queue) = RingBuffer::new(INPUT_CAPACITY);
    let stream = match supported.sample_format() {
        SampleFormat::F32 => build_input::<f32>(device, config, tx, &stats),
        SampleFormat::I16 => build_input::<i16>(device, config, tx, &stats),
        _ => build_input::<u16>(device, config, tx, &stats),
    }?;
    stream.play()?;
    println!("48 kHz input: {device}");
    Ok(Endpoint {
        id,
        queue: Some(queue),
        stats,
        initial_period: 0,
        _stream: stream,
    })
}

fn open_output(
    device: &Device,
    id: DeviceId,
    quantum: Option<u32>,
    muted: &Arc<AtomicBool>,
) -> Result<Output, Box<dyn Error>> {
    let supported = at_48k(device.supported_output_configs()?, true)?;
    let config = stream_config(&supported, quantum)?;
    let channels = config.channels;
    let stats = Arc::new(StreamStats::default());
    let (mut queue, rx) = RingBuffer::new(OUTPUT_CAPACITY);
    let stream = match supported.sample_format() {
        SampleFormat::F32 => build_output::<f32>(device, config, rx, &stats, muted),
        SampleFormat::I16 => build_output::<i16>(device, config, rx, &stats, muted),
        _ => build_output::<u16>(device, config, rx, &stats, muted),
    }?;
    let period = stream
        .buffer_size()
        .map_or(QUANTUM_SAMPLES * 2, |frames| frames as usize);
    let target = period.saturating_add(QUANTUM_SAMPLES * 2);
    if target > OUTPUT_CAPACITY {
        return Err(
            "output device period exceeds the queue; select a smaller device buffer".into(),
        );
    }
    // The initial callback can exceed the nominal period. Prime with silence
    // before switching to the normal queue target in the media loop.
    let prefill = (target + period).min(OUTPUT_CAPACITY);
    let (_, remaining) = queue.push_partial_slice(&[[0; 2]; OUTPUT_CAPACITY][..prefill]);
    debug_assert!(remaining.is_empty());
    stats.period.store(period, Relaxed);
    stream.play()?;
    println!("48 kHz output: {device}, {channels} channels, initial period {period} frames");
    Ok(Endpoint {
        id,
        queue: Some(queue),
        stats,
        initial_period: period,
        _stream: stream,
    })
}

fn at_48k(
    ranges: impl Iterator<Item = SupportedStreamConfigRange>,
    prefer_stereo: bool,
) -> Result<SupportedStreamConfig, Box<dyn Error>> {
    ranges
        .filter(|range| {
            matches!(
                range.sample_format(),
                SampleFormat::F32 | SampleFormat::I16 | SampleFormat::U16
            )
        })
        .filter_map(|range| range.try_with_sample_rate(PCM_RATE))
        .min_by_key(|config| (prefer_stereo && config.channels() != 2, config.channels()))
        .ok_or_else(|| "device has no supported 48 kHz PCM format".into())
}

fn stream_config(
    supported: &SupportedStreamConfig,
    quantum: Option<u32>,
) -> Result<StreamConfig, Box<dyn Error>> {
    let mut config = supported.config();
    if let Some(frames) = quantum {
        if matches!(
            supported.buffer_size(),
            SupportedBufferSize::Range { min, max } if !(*min..=*max).contains(&frames)
        ) {
            return Err(format!("device does not support a {frames}-sample callback").into());
        }
        config.buffer_size = BufferSize::Fixed(frames);
    }
    Ok(config)
}

fn build_input<T: SizedSample>(
    device: &Device,
    config: StreamConfig,
    mut tx: Producer<i16>,
    stats: &Arc<StreamStats>,
) -> Result<Stream, cpal::Error>
where
    i16: FromSample<T>,
{
    let channels = usize::from(config.channels);
    let failed = Arc::clone(stats);
    let stats = Arc::clone(stats);
    device.build_input_stream(
        config,
        move |input: &[T], _| {
            stats.started.store(true, Relaxed);
            let mut dropped = 0_usize;
            let mut pcm = [0; CALLBACK_BATCH_FRAMES];
            for block in input.chunks(CALLBACK_BATCH_FRAMES * channels) {
                let frames = block.len() / channels;
                for (sample, frame) in pcm.iter_mut().zip(block.chunks_exact(channels)) {
                    *sample = i16::from_sample(frame[0]);
                }
                let (_, remaining) = tx.push_partial_slice(&pcm[..frames]);
                dropped += remaining.len();
            }
            if dropped != 0 {
                stats.missed.fetch_add(dropped as u64, Relaxed);
            }
        },
        move |_| failed.failed.store(true, Relaxed),
        None,
    )
}

fn build_output<T: SizedSample + FromSample<i16>>(
    device: &Device,
    config: StreamConfig,
    mut rx: Consumer<StereoSample>,
    stats: &Arc<StreamStats>,
    muted: &Arc<AtomicBool>,
) -> Result<Stream, cpal::Error> {
    let channels = usize::from(config.channels);
    let failed = Arc::clone(stats);
    let stats = Arc::clone(stats);
    let muted = Arc::clone(muted);
    device.build_output_stream(
        config,
        move |output: &mut [T], _| {
            stats.started.store(true, Relaxed);
            let frames = output.len() / channels;
            stats.period.fetch_max(frames, Relaxed);
            stats.last_period.store(frames, Relaxed);
            let muted = muted.load(Relaxed);
            let mut missing = 0_usize;
            let mut pcm = [[0; 2]; CALLBACK_BATCH_FRAMES];
            for block in output.chunks_mut(CALLBACK_BATCH_FRAMES * channels) {
                let frames = block.len() / channels;
                let (_, remaining) = rx.pop_partial_slice(&mut pcm[..frames]);
                missing += remaining.len();
                remaining.fill([0; 2]);
                if muted || channels > 2 {
                    block.fill(T::from_sample(0));
                }
                if muted {
                    continue;
                }
                if channels == 1 {
                    for (mono, &[left, right]) in block.iter_mut().zip(&pcm) {
                        let sample = ((i32::from(left) + i32::from(right)) / 2) as i16;
                        *mono = T::from_sample(sample);
                    }
                } else {
                    for (frame, &[left, right]) in block.chunks_exact_mut(channels).zip(&pcm) {
                        frame[0] = T::from_sample(left);
                        frame[1] = T::from_sample(right);
                    }
                }
            }
            if missing != 0 {
                stats.missed.fetch_add(missing as u64, Relaxed);
            }
        },
        move |_| failed.failed.store(true, Relaxed),
        None,
    )
}
