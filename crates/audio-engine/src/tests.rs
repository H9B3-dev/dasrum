use super::*;

fn packet(duration: FrameDuration, index: u64, value: i16) -> Vec<u8> {
    let samples = [value; MAX_FRAME_SAMPLES];
    PcmFrame::new(
        duration,
        index * duration.samples() as u64,
        &samples[..duration.samples()],
    )
    .unwrap()
    .encode(&mut [0; MAX_PACKET_BYTES])
    .to_vec()
}

#[test]
fn capture_batches_arbitrary_blocks_into_both_wire_sizes() {
    for duration in [FrameDuration::Ms1_25, FrameDuration::Ms2_5] {
        let mut engine = PcmEngine::new(duration, 4).unwrap();
        let samples: Vec<i16> = (0..duration.samples() * 2)
            .map(|sample| sample as i16)
            .collect();
        let mut packets = Vec::new();
        for block in samples.chunks(23) {
            engine.capture(block, |bytes| {
                packets.push(PcmFrame::decode(duration, bytes).unwrap())
            });
        }
        assert_eq!(packets.len(), 2);
        for (index, frame) in packets.iter().enumerate() {
            let offset = index * duration.samples();
            assert_eq!(frame.first_sample(), offset as u64);
            assert_eq!(
                frame.samples(),
                &samples[offset..offset + duration.samples()]
            );
        }
    }
}

#[test]
fn mixes_four_remote_inputs_and_keeps_the_second_half_of_long_frames() {
    let duration = FrameDuration::Ms2_5;
    let mut engine = PcmEngine::new(duration, 2).unwrap();
    for slot in 0..MAX_REMOTE_PEERS {
        engine.set_connected(slot, true).unwrap();
        engine.receive(slot, &packet(duration, 0, 4_000)).unwrap();
    }
    assert_eq!(
        engine.set_connected(MAX_REMOTE_PEERS, true),
        Err(EngineError::PeerSlot)
    );
    let mut samples = [0; QUANTUM_SAMPLES];
    for _ in 0..2 {
        assert_eq!(engine.render(&mut samples), [None; MAX_REMOTE_PEERS]);
        assert_eq!(samples, [0; QUANTUM_SAMPLES]);
    }
    let timings = engine.render(&mut samples);
    assert_eq!(timings.iter().flatten().count(), 4);
    assert_eq!(samples, [16_000; QUANTUM_SAMPLES]);
    assert_eq!(engine.render(&mut samples), [None; MAX_REMOTE_PEERS]);
    assert_eq!(samples, [16_000; QUANTUM_SAMPLES]);
}

#[test]
fn receives_a_reordered_start_once_and_drops_packets_after_the_deadline() {
    let duration = FrameDuration::Ms1_25;
    let mut engine = PcmEngine::new(duration, 2).unwrap();
    engine.set_connected(0, true).unwrap();
    assert_eq!(
        engine.receive(0, &packet(duration, 2, 200)),
        Ok(Arrival::Queued)
    );
    assert_eq!(
        engine.receive(0, &packet(duration, 1, 100)),
        Ok(Arrival::Queued)
    );
    assert_eq!(
        engine.receive(0, &packet(duration, 1, 100)),
        Ok(Arrival::Duplicate)
    );
    assert_eq!(
        engine.receive(0, &packet(duration, 40, 900)),
        Ok(Arrival::OutsideWindow)
    );

    let mut samples = [0; QUANTUM_SAMPLES];
    engine.render(&mut samples);
    engine.render(&mut samples);
    engine.render(&mut samples);
    assert_eq!(samples, [100; QUANTUM_SAMPLES]);
    engine.render(&mut samples);
    assert_eq!(samples, [200; QUANTUM_SAMPLES]);
    engine.render(&mut samples);
    assert_eq!(
        engine.receive(0, &packet(duration, 3, 300)),
        Ok(Arrival::Late)
    );
    let stats = engine.stats(0).unwrap();
    assert_eq!(
        (stats.dropouts, stats.missing_frames, stats.late_packets),
        (1, 1, 1)
    );
}

#[test]
fn a_peer_outage_rebuffers_without_stalling_the_other_peer() {
    let duration = FrameDuration::Ms1_25;
    let mut engine = PcmEngine::new(duration, 1).unwrap();
    engine.set_connected(0, true).unwrap();
    engine.set_connected(1, true).unwrap();
    engine.receive(0, &packet(duration, 0, 300)).unwrap();

    let mut samples = [0; QUANTUM_SAMPLES];
    for quantum in 0..=REBUFFER_AFTER_QUANTA + 2 {
        engine.receive(1, &packet(duration, quantum, 100)).unwrap();
        let timing = engine.render(&mut samples);
        if quantum > 0 {
            assert!(timing[1].is_some());
        }
    }
    assert_eq!(engine.stats(1).unwrap().dropouts, 0);
    assert_eq!(
        engine.receive(0, &packet(duration, 0, 300)),
        Ok(Arrival::Late)
    );
    engine.receive(0, &packet(duration, 80, 300)).unwrap();
    assert!(engine.render(&mut samples)[0].is_none());
    assert_eq!(
        engine.render(&mut samples)[0].unwrap().source_sample,
        80 * QUANTUM_SAMPLES as u64
    );
    assert_eq!(engine.stats(0).unwrap().dropouts, 1);
}

#[test]
fn adaptive_buffer_only_grows_for_the_peer_with_late_packets() {
    let duration = FrameDuration::Ms1_25;
    let mut engine = PcmEngine::new_adaptive(duration, 2).unwrap();
    engine.set_connected(0, true).unwrap();
    engine.set_connected(1, true).unwrap();
    let mut samples = [0; QUANTUM_SAMPLES];

    for quantum in 0..=800 {
        engine.receive(1, &packet(duration, quantum, 100)).unwrap();
        if !matches!(quantum, 100 | 200) {
            engine.receive(0, &packet(duration, quantum, 100)).unwrap();
        }
        if matches!(quantum, 104 | 204) {
            assert_eq!(
                engine.receive(0, &packet(duration, quantum - 4, 100)),
                Ok(Arrival::Late)
            );
        }
        engine.render(&mut samples);
    }

    assert_eq!(engine.stats(0).unwrap().target_delay_quanta, 3);
    assert_eq!(engine.stats(1).unwrap().target_delay_quanta, 2);
    assert_eq!(engine.stats(1).unwrap().dropouts, 0);
}

#[test]
fn adaptive_playout_advances_fast_sources_and_slows_slow_sources() {
    let duration = FrameDuration::Ms1_25;
    let initial_delay = 8;
    let mut engine = PcmEngine::new_adaptive(duration, initial_delay).unwrap();
    let mut next_packet = [0; 2];
    let mut last_timing = [None; 2];
    let mut samples = [0; QUANTUM_SAMPLES];

    for slot in 0..2 {
        engine.set_connected(slot, true).unwrap();
    }
    for quantum in 0..20_000 {
        for (slot, rate) in [1_000_250, 999_750].into_iter().enumerate() {
            let newest = quantum * rate / 1_000_000;
            while next_packet[slot] <= newest {
                engine
                    .receive(slot, &packet(duration, next_packet[slot], 100))
                    .unwrap();
                next_packet[slot] += 1;
            }
        }
        for (last, timing) in last_timing.iter_mut().zip(engine.render(&mut samples)) {
            *last = timing.or(*last);
        }
    }

    let initial_offset = u64::from(initial_delay) * QUANTUM_SAMPLES as u64;
    let [fast, slow] = last_timing.map(Option::unwrap);
    assert!(fast.output_sample < fast.source_sample + initial_offset);
    assert!(slow.output_sample > slow.source_sample + initial_offset);
    assert!(engine.stats(0).unwrap().drift_ppm > 0);
    assert!(engine.stats(1).unwrap().drift_ppm < 0);
    assert_eq!(engine.stats(0).unwrap().dropouts, 0);
    assert_eq!(engine.stats(1).unwrap().dropouts, 0);
}

#[test]
fn each_peer_has_independent_stereo_gain_and_mute() {
    let duration = FrameDuration::Ms1_25;
    let mut engine = PcmEngine::new(duration, 1).unwrap();
    let mut other_listener = PcmEngine::new(duration, 1).unwrap();
    for (slot, value) in [2_000, 3_000, 9_000].into_iter().enumerate() {
        for listener in [&mut engine, &mut other_listener] {
            listener.set_connected(slot, true).unwrap();
            listener.receive(slot, &packet(duration, 0, value)).unwrap();
        }
    }
    engine
        .set_peer_mix(
            0,
            PeerMix {
                volume: 0.5,
                pan: -1.0,
                ..PeerMix::default()
            },
        )
        .unwrap();
    engine
        .set_peer_mix(
            1,
            PeerMix {
                pan: 1.0,
                ..PeerMix::default()
            },
        )
        .unwrap();
    engine
        .set_peer_mix(
            2,
            PeerMix {
                muted: true,
                ..PeerMix::default()
            },
        )
        .unwrap();

    let mut frames = [[0; 2]; QUANTUM_SAMPLES];
    engine.render_stereo(&mut frames);
    let timings = engine.render_stereo(&mut frames);
    assert!(timings[2].is_some());
    assert_eq!(frames, [[1_000, 3_000]; QUANTUM_SAMPLES]);
    other_listener.render_stereo(&mut frames);
    other_listener.render_stereo(&mut frames);
    assert_eq!(frames, [[14_000, 14_000]; QUANTUM_SAMPLES]);
}

#[test]
fn output_mute_keeps_the_playout_clock_running() {
    let duration = FrameDuration::Ms1_25;
    let mut engine = PcmEngine::new(duration, 1).unwrap();
    engine.set_connected(0, true).unwrap();
    for frame in 0..2 {
        engine.receive(0, &packet(duration, frame, 700)).unwrap();
    }
    let mut samples = [0; QUANTUM_SAMPLES];
    engine.render(&mut samples);
    engine.set_output_muted(true);
    assert!(engine.render(&mut samples)[0].is_some());
    assert_eq!(samples, [0; QUANTUM_SAMPLES]);
    engine.set_output_muted(false);
    assert_eq!(
        engine.render(&mut samples)[0].unwrap().source_sample,
        QUANTUM_SAMPLES as u64
    );
    assert_eq!(samples, [700; QUANTUM_SAMPLES]);
}

#[test]
fn microphone_mute_clears_pending_audio_and_keeps_packet_positions() {
    let duration = FrameDuration::Ms2_5;
    let mut engine = PcmEngine::new(duration, 2).unwrap();
    let mut emitted = Vec::new();
    let mut push = |packet: &[u8]| emitted.push(PcmFrame::decode(duration, packet).unwrap());
    engine.capture(&[900; QUANTUM_SAMPLES], &mut push);
    engine.set_microphone_muted(true);
    engine.capture(&[900; QUANTUM_SAMPLES], &mut push);
    engine.set_microphone_muted(false);
    engine.capture(&[400; MAX_FRAME_SAMPLES], &mut push);
    assert_eq!(emitted.len(), 2);
    assert_eq!(emitted[0].samples(), &[0; MAX_FRAME_SAMPLES]);
    assert_eq!(emitted[1].first_sample(), MAX_FRAME_SAMPLES as u64);
    assert_eq!(emitted[1].samples(), &[400; MAX_FRAME_SAMPLES]);
}

#[test]
fn fixed_receive_delay_changes_only_the_selected_local_peer() {
    let duration = FrameDuration::Ms1_25;
    let mut engine = PcmEngine::new_adaptive(duration, 2).unwrap();
    for slot in 0..2 {
        engine.set_connected(slot, true).unwrap();
        engine.receive(slot, &packet(duration, 0, 100)).unwrap();
    }
    engine.set_receive_delay(0, ReceiveDelay::Fixed(4)).unwrap();
    assert_eq!(
        engine.set_receive_delay(1, ReceiveDelay::Fixed(0)),
        Err(EngineError::Delay)
    );
    let mut samples = [0; QUANTUM_SAMPLES];
    for tick in 0..=4 {
        let timing = engine.render(&mut samples);
        assert_eq!(timing[0].is_some(), tick == 4);
        assert_eq!(timing[1].is_some(), tick == 2);
    }
    assert_eq!(engine.stats(0).unwrap().target_delay_quanta, 4);
    assert_eq!(engine.stats(1).unwrap().target_delay_quanta, 2);
    assert_eq!(engine.receive_delay(0), Some(ReceiveDelay::Fixed(4)));
    assert_eq!(engine.receive_delay(1), Some(ReceiveDelay::Automatic));
    engine
        .set_receive_delay(0, ReceiveDelay::Automatic)
        .unwrap();
    assert_eq!(engine.receive_delay(0), Some(ReceiveDelay::Automatic));
}

#[test]
fn equalizer_attenuates_a_low_frequency_component() {
    let duration = FrameDuration::Ms1_25;
    let mut engine = PcmEngine::new(duration, 1).unwrap();
    engine.set_connected(0, true).unwrap();
    engine
        .set_peer_mix(
            0,
            PeerMix {
                equalizer: Equalizer {
                    low_db: -6.0,
                    ..Equalizer::default()
                },
                ..PeerMix::default()
            },
        )
        .unwrap();
    let mut samples = [0; QUANTUM_SAMPLES];
    for index in 0..10 {
        engine.receive(0, &packet(duration, index, 1_000)).unwrap();
        engine.render(&mut samples);
    }
    assert!((490..=510).contains(&samples[QUANTUM_SAMPLES - 1]));
}

#[test]
fn loss_and_recovery_fades_keep_their_sample_positions() {
    let duration = FrameDuration::Ms1_25;
    let mut engine = PcmEngine::new(duration, 1).unwrap();
    engine.set_connected(0, true).unwrap();
    engine.receive(0, &packet(duration, 0, 600)).unwrap();
    engine.receive(0, &packet(duration, 2, -600)).unwrap();
    let mut samples = [0; QUANTUM_SAMPLES];
    engine.render(&mut samples);
    engine.render(&mut samples);
    assert_eq!(samples, [600; QUANTUM_SAMPLES]);
    engine.render(&mut samples);
    assert_eq!(
        samples,
        std::array::from_fn(|index| 590 - index as i16 * 10)
    );
    engine.render(&mut samples);
    assert_eq!(
        samples,
        std::array::from_fn(|index| -10 - index as i16 * 10)
    );
}
