# Dasrum PCM engine

`PcmEngine` holds one local capture stream and four remote playout slots. It
uses 48 kHz mono, signed 16-bit PCM. Select 60 or 120 samples per network
message when creating the session. Both modes render in 60-sample quanta.

The host adapts device blocks to the render quantum and sends each captured
message to the connected peers. It supplies received bytes before the next
render call. The engine reorders within a bounded window, drops late messages,
and fades through gaps. An extended gap primes only the affected peer again.
The core supports either a fixed receive delay or per-peer adaptive playout.
In adaptive mode, repeated late arrivals grow the receive delay by 1.25 ms,
and sustained clean playback lets it shrink. The receive target ranges from
one packet to 30 ms. The engine also tracks long-term differences between the
sender's sample clock and the local playback clock and corrects them gradually.

## Compare frame sizes

```sh
cargo run --release --locked -p audio-engine --bin pcm-compare -- both 5 fixed
cargo run --release --locked -p audio-engine --bin pcm-compare -- both 5 adaptive
```

The first argument selects `both`, `1.25`, or `2.5`. The second is the receive
delay in milliseconds, in steps of 1.25 ms. It defaults to 5 ms and must be
at least as long as the selected frame. The third selects `fixed` (default) or
`adaptive`.

Each run simulates 30 seconds of a five-peer mesh over a clean path, a path
with arrival jitter, and a path with jitter plus packet loss. Capture and
playout use the same simulated clock. The percentile columns cover played
frames. Dropouts count runs of missed deadlines across all links, and
concealment is their total duration, including rebuffering.

The results exclude physical audio devices, operating-system scheduling and
WebRTC. Verify the 10 ms input-to-output target separately by recording the
source and the receiving device's output together on a real connection.

## Run a five-person LAN audio test

Check the default input and output devices on each computer first:

```sh
cargo run --release --locked -p audio-lan -- probe
```

On one computer start `host`. On each of the four others start `join` with its
own local IPv4 address and the same host address. The room starts when all five
participants have established their direct audio channels. Use headphones to
avoid feedback.

```sh
cargo run --release --locked -p audio-lan -- host 192.168.1.10:47300 5 1.25 30
cargo run --release --locked -p audio-lan -- join 192.168.1.11 192.168.1.10:47300
cargo run --release --locked -p audio-lan -- join 192.168.1.12 192.168.1.10:47300
cargo run --release --locked -p audio-lan -- join 192.168.1.13 192.168.1.10:47300
cargo run --release --locked -p audio-lan -- join 192.168.1.14 192.168.1.10:47300
```

The host sets the room size (2–5, default 5), PCM frame length (default 2.5 ms),
and test duration (default 30 seconds). Guests receive those settings from the
host. Repeat with `2.5` to compare. Both modes start with a 5 ms adaptive receive
buffer for each remote participant. An optional final argument requests a device
callback size in samples. The test uses the default devices at 48 kHz, sends
the first input channel, and pans each remote mono stream into stereo for local
playback. An unavailable input sends silence. Local rendering continues while an
output device is unavailable so it can resume without replaying an old buffer.

The host coordinates setup over TCP on a trusted LAN. Every pair exchanges PCM
directly over an unordered WebRTC DataChannel without audio packet
retransmission. A five-person room establishes ten direct UDP connections.
Allow TCP to the host port and peer-to-peer UDP among all computers. The harness
uses host ICE candidates. Send queues are capped independently for each peer.
The test prints the network round-trip time, local receive buffer target, late
packets, dropouts and clock drift per peer, along with the local device underruns.
Network RTT and the receive target measure different portions of latency.

### Change local settings during a session

Type `help` into the running session to see the controls, and use `stats` to
list the remote member numbers. For example, these commands affect member 2
only on the listener's device:

```text
peer 2 delay 7.5
peer 2 delay auto
peer 2 pan -0.75
peer 2 volume 0.8
peer 2 eq -3 0 2
peer 2 mute
peer 2 on
```

Manual buffer targets use 1.25 ms increments, from one PCM frame to 30 ms.
Other participants keep their own target and mix. `mic mute` transmits silence
on the same timeline. `speakers mute` silences the local output. Resume with
`mic on` or `speakers on`.

Use `audio-lan devices` or the in-session `devices` command to list input and
output IDs. Enter `input DEVICE_ID` or `output DEVICE_ID` to switch while playing.
The default selection follows system device changes and checks once a second.
A selected device ID is used again when it reconnects. `input default` and
`output default` return to the system default.

Device discovery and stream changes run on a separate worker. The device
callbacks move samples in bounded batches. During a session the media loop
renders at the 1.25 ms engine cadence, even with 2.5 ms network frames, so a
large hardware callback does not advance all receive deadlines at once. It
uses the current callback size for the output queue target and primes a new
device with silence before normal playback.
