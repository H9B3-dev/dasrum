use std::{
    error::Error,
    io::{self, BufRead},
    sync::mpsc::{self, Receiver},
    thread,
};

use audio_engine::{Equalizer, MAX_DELAY_QUANTA, ReceiveDelay};

use crate::{
    device::{DeviceWorker, Direction},
    room::Room,
};

const HELP: &str = "\
stats                         List remote members, RTT and local buffer targets
mic mute|on                   Mute or unmute your microphone
speakers mute|on              Mute or unmute your whole output
peer N mute|on                Mute or unmute member N on your output
peer N volume GAIN            Set member N's volume (0 to 2)
peer N pan POSITION           Set left/right position (-1 to 1)
peer N eq LOW MID HIGH        Set EQ gains in dB (-12 to 12)
peer N delay auto|MS           Set your receive buffer for member N
devices                       List audio devices and IDs
input default|DEVICE_ID       Switch your input device
output default|DEVICE_ID      Switch your output device";

pub(crate) fn commands() -> Receiver<String> {
    let (send, receive) = mpsc::sync_channel(16);
    thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    receive
}

pub(crate) fn apply(
    room: &mut Room,
    devices: &DeviceWorker,
    line: &str,
) -> Result<(), Box<dyn Error>> {
    let line = line.trim();
    let (verb, arguments) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let arguments = arguments.trim();
    match verb {
        "" => {}
        "help" => println!("{HELP}"),
        "stats" => room.report(),
        "devices" => devices.list()?,
        "input" => devices.select(Direction::Input, arguments)?,
        "output" => devices.select(Direction::Output, arguments)?,
        "mic" => room.engine.set_microphone_muted(mute(arguments)?),
        "speakers" => {
            let muted = mute(arguments)?;
            room.engine.set_output_muted(muted);
            devices.set_output_muted(muted);
        }
        "peer" => {
            let fields: Vec<_> = arguments.split_whitespace().collect();
            let [member, command, values @ ..] = fields.as_slice() else {
                return Err("use peer MEMBER COMMAND".into());
            };
            let slot = room
                .slot(member.parse()?)
                .ok_or("member is not a remote participant in this room")?;
            let mut settings = room
                .engine
                .peer_mix(slot)
                .ok_or("member has no mixer channel")?;
            match (*command, values) {
                ("delay", ["auto"]) => room
                    .engine
                    .set_receive_delay(slot, ReceiveDelay::Automatic)?,
                ("delay", [value]) => room
                    .engine
                    .set_receive_delay(slot, ReceiveDelay::Fixed(delay_quanta(value)?))?,
                ("mute" | "on", []) => {
                    settings.muted = *command == "mute";
                    room.engine.set_peer_mix(slot, settings)?;
                }
                ("volume", [gain]) => {
                    settings.volume = gain.parse()?;
                    room.engine.set_peer_mix(slot, settings)?;
                }
                ("pan", [pan]) => {
                    settings.pan = pan.parse()?;
                    room.engine.set_peer_mix(slot, settings)?;
                }
                ("eq", [low, mid, high]) => {
                    settings.equalizer = Equalizer {
                        low_db: low.parse()?,
                        mid_db: mid.parse()?,
                        high_db: high.parse()?,
                    };
                    room.engine.set_peer_mix(slot, settings)?;
                }
                _ => return Err("unknown peer control; type help".into()),
            }
        }
        _ => return Err("unknown audio command; type help".into()),
    }
    Ok(())
}

fn mute(mode: &str) -> Result<bool, Box<dyn Error>> {
    match mode {
        "mute" => Ok(true),
        "on" => Ok(false),
        _ => Err("use mute or on".into()),
    }
}

fn delay_quanta(value: &str) -> Result<u8, Box<dyn Error>> {
    let quanta = value.parse::<f32>()? / 1.25;
    if (1.0..=f32::from(MAX_DELAY_QUANTA)).contains(&quanta) && quanta.fract() == 0.0 {
        Ok(quanta as u8)
    } else {
        Err("use auto or a receive buffer in 1.25 ms increments up to 30 ms".into())
    }
}
