use pc88_opna::{Bank, IrqEdge, Opna, PcmSample, RhythmVoice};
use pc88_time::ClockRatio;
use std::num::{NonZeroU32, NonZeroU64};

fn chip(scale: u64) -> Opna {
    Opna::new(ClockRatio::new(1, NonZeroU64::new(scale).unwrap()))
}

fn write(chip: &mut Opna, bank: Bank, addr: u8, value: u8) -> Option<IrqEdge> {
    chip.select_address(bank, addr);
    chip.write_data(bank, value)
}

fn ext(chip: &mut Opna, addr: u8, value: u8) -> Option<IrqEdge> {
    write(chip, Bank::Extended, addr, value)
}

fn render(chip: &mut Opna, ticks: u64) -> Vec<PcmSample> {
    let mut pcm = Vec::new();
    chip.advance_ticks_with_audio(ticks, |s| pcm.push(s))
        .unwrap();
    pcm
}

fn stereo(samples: &[PcmSample]) -> Vec<[i16; 2]> {
    samples.iter().map(|s| [s.left, s.right]).collect()
}

fn ram_write(chip: &mut Opna, address: u16, control: u8, bytes: &[u8]) {
    ext(chip, 0, 0x60);
    ext(chip, 1, control);
    let [lo, hi] = address.to_le_bytes();
    for (reg, value) in [(2, lo), (3, hi), (4, lo), (5, hi), (12, 0xff), (13, 0xff)] {
        ext(chip, reg, value);
    }
    for value in bytes {
        ext(chip, 8, *value);
    }
    ext(chip, 0, 0);
}

#[test]
fn six_rhythm_keys_map_to_injected_pcm_and_leave_missing_voices_silent() {
    for (index, voice) in RhythmVoice::ALL.into_iter().enumerate() {
        let mut opna = chip(1);
        let peak = 1000 * (index as i16 + 1);
        opna.set_rhythm_sample(
            voice,
            NonZeroU32::new(48_000).unwrap(),
            vec![[peak, -peak], [-peak, peak]],
        );
        write(&mut opna, Bank::Main, 0x11, 63);
        write(&mut opna, Bank::Main, 0x18 + index as u8, 0xdf);
        write(&mut opna, Bank::Main, 0x10, 0x3f ^ (1 << index));
        assert_eq!(stereo(&render(&mut opna, 250)), [[0; 2]; 3]);
        write(&mut opna, Bank::Main, 0x10, 1 << index);
        let mixed = peak / 10 * 7;
        assert_eq!(
            stereo(&render(&mut opna, 250)),
            [[mixed, -mixed], [-mixed, mixed], [0; 2]]
        );
    }
}

#[test]
fn rhythm_dump_retrigger_attenuation_and_resampling() {
    let mut opna = chip(1);
    opna.set_rhythm_sample(
        RhythmVoice::BassDrum,
        NonZeroU32::new(24_000).unwrap(),
        vec![[8000; 2], [4000; 2]],
    );
    write(&mut opna, Bank::Main, 0x11, 63);
    write(&mut opna, Bank::Main, 0x18, 0x9f);
    write(&mut opna, Bank::Main, 0x10, 1);
    assert_eq!(stereo(&render(&mut opna, 167)), [[5600, 0]; 2]);
    write(&mut opna, Bank::Main, 0x10, 0x81);
    assert_eq!(stereo(&render(&mut opna, 83)), [[0; 2]]);
    write(&mut opna, Bank::Main, 0x18, 0x97);
    write(&mut opna, Bank::Main, 0x10, 1);
    assert_eq!(
        stereo(&render(&mut opna, 500)),
        [[2807, 0], [2807, 0], [1403, 0], [1403, 0], [0, 0], [0, 0]]
    );
    write(&mut opna, Bank::Main, 0x11, 0);
    write(&mut opna, Bank::Main, 0x18, 0x80);
    write(&mut opna, Bank::Main, 0x10, 1);
    assert_eq!(stereo(&render(&mut opna, 84)), [[2, 0]]);
    write(&mut opna, Bank::Main, 0x18, 0x1f);
    assert_eq!(stereo(&render(&mut opna, 83)), [[0, 0]]);
}

#[test]
fn rhythm_matches_reference_rounding_and_fractional_sample_position() {
    let mut opna = chip(1);
    let mut input = vec![[45, -45]; 149];
    input[147] = [1000, -1000];
    opna.set_rhythm_sample(
        RhythmVoice::BassDrum,
        NonZeroU32::new(44_100).unwrap(),
        input,
    );
    write(&mut opna, Bank::Main, 0x11, 63);
    write(&mut opna, Bank::Main, 0x18, 0xdf);
    write(&mut opna, Bank::Main, 0x10, 1);
    let output = stereo(&render(&mut opna, 15_000));
    assert_eq!(output[0], [31, -31]);
    assert_eq!(
        output[159..164],
        [[31, -31], [31, -31], [700, -700], [31, -31], [0, 0]]
    );
}

#[test]
fn adpcm_ram_io_has_two_dummy_reads_and_includes_the_stop_block() {
    // An x1 DRAM takes eight accesses per byte.
    for (addr, format, count, latency) in [(0xffff, 0, 4, 576), (0x1fff, 2, 32, 72)] {
        let mut opna = chip(1);
        let data: Vec<_> = (1..=count).collect();
        ext(&mut opna, 0x10, 0x1b);
        ram_write(&mut opna, addr, format, &data);
        ext(&mut opna, 0x10, 0x80);
        ext(&mut opna, 0, 0x20);
        opna.select_address(Bank::Extended, 8);
        assert_eq!(opna.read_data(Bank::Extended), 0);
        assert_eq!(opna.read_data(Bank::Extended), 0);
        for &expected in &data {
            assert_eq!(opna.read_data(Bank::Extended), expected);
        }
        assert_eq!(opna.read_status(Bank::Extended) & 4, 0);
        assert_eq!(opna.advance_ticks(latency), Ok(Some(IrqEdge::Asserted)));
        assert_eq!(opna.read_status(Bank::Extended) & 4, 4);
        assert_eq!(opna.read_data(Bank::Extended), 0);
    }
}

fn playback(opna: &mut Opna, start: u8) {
    ext(opna, 0x10, 0x1b);
    ram_write(opna, 0, 0, &[0x07, 0x8f, 0x77, 0x00]);
    ext(opna, 0x10, 0x80);
    for (reg, value) in [(1, 0x80), (9, 0), (10, 0x80), (11, 255), (0, start)] {
        ext(opna, reg, value);
    }
}

#[test]
fn adpcm_interpolation_is_independent_of_the_guest_tick_grid() {
    let pcm = |guest_hz| {
        let ratio = ClockRatio::new(4_000_000, NonZeroU64::new(guest_hz).unwrap());
        let mut opna = Opna::new(ratio);
        ram_write(&mut opna, 0, 2, &[0x7f; 32]);
        for (reg, value) in [(1, 0xc2), (9, 0xff), (10, 0xff), (11, 255), (0, 0xb0)] {
            ext(&mut opna, reg, value);
        }
        stereo(&render(&mut opna, guest_hz.div_ceil(32)))
    };
    let nominal = pcm(8_000_000);
    let native = pcm(7_987_248);
    assert_eq!(native.len(), nominal.len());
    for (index, (actual, expected)) in native.iter().zip(&nominal).enumerate() {
        assert_eq!(actual, expected, "PCM frame {}", index + 1);
    }
    assert_eq!(nominal[1467], [-7934; 2]);
}

#[test]
fn adpcm_captures_the_odd_tick_sample_before_a_volume_write() {
    let mut opna = chip(2);
    playback(&mut opna, 0xa0);
    assert_eq!(render(&mut opna, 667).len(), 3);
    ext(&mut opna, 11, 0);
    assert_eq!(stereo(&render(&mut opna, 1)), [[161, 0]]);
    assert_eq!(stereo(&render(&mut opna, 166)), [[0, 0]]);
}

#[test]
fn adpcm_eos_is_timed_from_a_start_on_an_odd_tick() {
    let mut opna = chip(2);
    opna.advance_ticks(1).unwrap();
    playback(&mut opna, 0xa0);
    assert_eq!(opna.advance_ticks(2303), Ok(None));
    assert_eq!(opna.advance_ticks(1), Ok(Some(IrqEdge::Asserted)));
}

#[test]
fn adpcm_delta_n_controls_pcm_and_eos_at_both_guest_clock_rates() {
    for scale in [1, 2] {
        let mut opna = chip(scale);
        playback(&mut opna, 0xa0);
        assert_eq!(opna.read_status(Bank::Extended) & 0x24, 0x20);
        let samples = render(&mut opna, 1100 * scale);
        let expected = if scale == 1 {
            [
                0, 6, 54, 163, 184, 167, -50, -101, 437, 1361, 2647, 3100, 3308,
            ]
        } else {
            [
                0, 6, 54, 161, 184, 167, -48, -101, 437, 1353, 2647, 3100, 3306,
            ]
        };
        assert_eq!(stereo(&samples), expected.map(|value| [value, 0]));
        assert_eq!(opna.read_status(Bank::Extended) & 0x24, 0x20);
        assert_eq!(opna.advance_ticks(52 * scale), Ok(Some(IrqEdge::Asserted)));
        assert_eq!(opna.read_status(Bank::Extended) & 0x24, 4);
        assert_eq!(ext(&mut opna, 0x10, 0x80), Some(IrqEdge::Cleared));
        let tail = stereo(&render(&mut opna, 3000 * scale));
        let fade_start = if scale == 1 {
            [3308, 3204, 3101, 2997, 2894, 2791]
        } else {
            [3306, 3202, 3099, 2996, 2892, 2789]
        };
        assert_eq!(tail[..6], fade_start.map(|left| [left, 0]));
        assert_eq!(tail[31], [103, 0]);
        assert!(tail[32..].iter().all(|sample| *sample == [0; 2]));
    }
}

#[test]
fn adpcm_repeat_restarts_the_decoder_after_the_last_low_nibble() {
    for scale in [1, 2] {
        let mut opna = chip(scale);
        playback(&mut opna, 0xb0);
        let pcm = render(&mut opna, 2000 * scale);
        let after_repeat = if scale == 1 { 862 } else { 876 };
        assert_eq!(
            stereo(&pcm[13..19]),
            [3489, 2965, after_repeat, 73, 180, 181].map(|left| [left, 0])
        );
        assert_eq!(opna.read_status(Bank::Extended) & 0x24, 0x20);
    }
}

#[test]
fn discarded_audio_preserves_the_adpcm_fade_after_eos() {
    let mut contiguous = chip(1);
    playback(&mut contiguous, 0xa0);
    let expected: Vec<_> = render(&mut contiguous, 4000)
        .into_iter()
        .filter(|sample| sample.tick.value() > 1800)
        .collect();
    assert!(expected.iter().any(|sample| sample.left != 0));

    let mut split = chip(1);
    playback(&mut split, 0xa0);
    assert_eq!(split.advance_ticks(1800), Ok(Some(IrqEdge::Asserted)));
    assert_eq!(render(&mut split, 2200), expected);
}

#[test]
fn ram_limit_wraps_and_the_final_two_reads_do_not_wait_for_brdy() {
    let mut opna = chip(1);
    ext(&mut opna, 0x10, 0x13);
    ext(&mut opna, 0, 0x60);
    ext(&mut opna, 2, 0xff);
    ext(&mut opna, 3, 0xff);
    ext(&mut opna, 12, 0xff);
    ext(&mut opna, 13, 0xff);
    for value in 1..=9 {
        ext(&mut opna, 8, value);
    }
    assert_eq!(opna.read_status(Bank::Extended) & 0x0c, 0);
    assert_eq!(opna.advance_ticks(575), Ok(None));
    assert_eq!(opna.advance_ticks(1), Ok(Some(IrqEdge::Asserted)));
    assert_eq!(opna.read_status(Bank::Extended) & 0x0c, 0x0c);
    ext(&mut opna, 0, 0);
    ext(&mut opna, 0x10, 0x80);
    ext(&mut opna, 0, 0x20);
    opna.select_address(Bank::Extended, 8);
    for expected in [0, 0, 1, 2, 3, 4, 5] {
        assert_eq!(opna.read_data(Bank::Extended), expected);
        assert_eq!(opna.read_status(Bank::Extended) & 0x0c, 0);
        opna.advance_ticks(576).unwrap();
        assert_eq!(opna.read_status(Bank::Extended) & 0x0c, 8);
    }
    assert_eq!(opna.read_data(Bank::Extended), 6);
    assert_eq!(opna.advance_ticks(576), Ok(None));
    assert_eq!(opna.read_status(Bank::Extended) & 0x0c, 0);
    assert_eq!(opna.read_data(Bank::Extended), 7);
    assert_eq!(opna.read_status(Bank::Extended) & 0x0c, 0);
    assert_eq!(opna.read_data(Bank::Extended), 8);
    assert_eq!(opna.read_status(Bank::Extended) & 0x0c, 0);
    assert_eq!(opna.advance_ticks(575), Ok(None));
    assert_eq!(opna.advance_ticks(1), Ok(Some(IrqEdge::Asserted)));
    assert_eq!(opna.read_status(Bank::Extended) & 0x0c, 4);
    assert_eq!(opna.read_data(Bank::Extended), 0);
}

#[test]
fn adpcm_irq_enable_gates_the_pin_and_all_flags_reset_together() {
    let mut opna = chip(1);
    playback(&mut opna, 0xa0);
    write(&mut opna, Bank::Main, 0x29, 0x1b);
    assert_eq!(opna.advance_ticks(1152), Ok(None));
    assert_eq!(opna.read_status(Bank::Extended) & 4, 4);
    assert_eq!(
        write(&mut opna, Bank::Main, 0x29, 0x1f),
        Some(IrqEdge::Asserted)
    );
    ext(&mut opna, 0x10, 0x1a);
    write(&mut opna, Bank::Main, 0x24, 0xff);
    write(&mut opna, Bank::Main, 0x25, 3);
    write(&mut opna, Bank::Main, 0x27, 5);
    opna.advance_ticks(72).unwrap();
    assert_eq!(opna.read_status(Bank::Extended) & 5, 5);
    assert_eq!(ext(&mut opna, 0x10, 0x80), Some(IrqEdge::Cleared));
    assert_eq!(opna.read_status(Bank::Extended) & 0x1f, 0);
    assert_eq!(opna.read_status(Bank::Main) & 3, 0);
    assert_eq!(opna.advance_ticks(72), Ok(Some(IrqEdge::Asserted)));
}

#[test]
fn discarded_audio_preserves_rhythm_and_adpcm_positions() {
    let setup = || {
        let mut opna = chip(1);
        playback(&mut opna, 0xb0);
        let frames: Vec<_> = (1000..1040).map(|value| [value; 2]).collect();
        opna.set_rhythm_sample(RhythmVoice::Snare, NonZeroU32::new(32_000).unwrap(), frames);
        write(&mut opna, Bank::Main, 0x11, 63);
        write(&mut opna, Bank::Main, 0x19, 0x5f);
        write(&mut opna, Bank::Main, 0x10, 2);
        opna
    };
    let mut contiguous = setup();
    let expected: Vec<_> = render(&mut contiguous, 3000)
        .into_iter()
        .filter(|s| s.tick.value() > 599)
        .collect();
    let mut split = setup();
    split.advance_ticks(599).unwrap();
    assert_eq!(render(&mut split, 2401), expected);
}

#[test]
fn adpcm_repeat_reset_and_cpu_buffer_are_distinct_modes() {
    let mut opna = chip(1);
    playback(&mut opna, 0xb0);
    assert!(render(&mut opna, 4000).iter().any(|s| s.left != 0));
    assert_eq!(opna.read_status(Bank::Extended) & 0x24, 0x20);
    ext(&mut opna, 0, 0x01);
    assert_eq!(opna.read_status(Bank::Extended) & 0x24, 0);
    ext(&mut opna, 0x10, 0x17);
    assert_eq!(ext(&mut opna, 0, 0x80), Some(IrqEdge::Asserted));
    assert_eq!(opna.read_status(Bank::Extended) & 0x28, 0x08);
    ext(&mut opna, 8, 0x77);
    assert_eq!(opna.read_status(Bank::Extended) & 0x28, 0x20);
    assert_eq!(opna.advance_ticks(143), Ok(None));
    assert_eq!(opna.advance_ticks(1), Ok(Some(IrqEdge::Asserted)));
    assert_eq!(opna.read_status(Bank::Extended) & 0x28, 0x28);
}

#[test]
fn adpcm_cpu_can_queue_the_next_byte_while_rendering_the_low_nibble() {
    for scale in [1, 2] {
        let mut opna = chip(scale);
        for (reg, value) in [(0x10, 0x17), (1, 0x80), (9, 0), (10, 0x80), (11, 255)] {
            ext(&mut opna, reg, value);
        }
        ext(&mut opna, 0, 0x80);
        ext(&mut opna, 8, 0x07);
        opna.advance_ticks(144 * scale).unwrap();
        assert_eq!(opna.read_status(Bank::Extended) & 0x2c, 0x28);
        assert_eq!(ext(&mut opna, 8, 0x8f), Some(IrqEdge::Cleared));
        ext(&mut opna, 8, 0xff);
        ext(&mut opna, 0, 0x81);
        assert_eq!(opna.read_status(Bank::Extended) & 0x2c, 0x20);
        assert_eq!(opna.advance_ticks(287 * scale), Ok(None));
        assert_eq!(opna.advance_ticks(scale), Ok(Some(IrqEdge::Asserted)));
        assert_eq!(opna.read_status(Bank::Extended) & 0x2c, 0x28);
        assert_eq!(opna.advance_ticks(868 * scale), Ok(None));
        assert_eq!(opna.read_status(Bank::Extended) & 0x2c, 0x28);
        assert_eq!(ext(&mut opna, 8, 0x77), Some(IrqEdge::Cleared));
        let resumed = if scale == 1 { 243 } else { 239 };
        assert_eq!(
            stereo(&render(&mut opna, 450 * scale)),
            [-223, -223, -223, resumed, 880, 2167].map(|left| [left, 0])
        );
        assert_eq!(ext(&mut opna, 0, 0), Some(IrqEdge::Cleared));
        assert_eq!(opna.read_status(Bank::Extended) & 0x2c, 0);
    }
}

#[test]
fn an_x8_dram_write_raises_brdy_after_one_service_interval() {
    let mut opna = chip(1);
    ext(&mut opna, 0x10, 0x13);
    ext(&mut opna, 0, 0x60);
    ext(&mut opna, 1, 2);
    ext(&mut opna, 8, 0x5a);
    assert_eq!(opna.advance_ticks(71), Ok(None));
    assert_eq!(opna.advance_ticks(1), Ok(Some(IrqEdge::Asserted)));
    assert_eq!(opna.read_status(Bank::Extended) & 0x08, 0x08);
}

#[test]
fn an_irq_reset_while_an_x1_dram_write_is_in_progress_keeps_its_brdy() {
    let mut opna = chip(1);
    ext(&mut opna, 0x10, 0);
    ext(&mut opna, 0, 0x60);
    ext(&mut opna, 1, 0);
    ext(&mut opna, 8, 0xff);
    opna.advance_ticks(79).unwrap();
    ext(&mut opna, 0x10, 0x80);
    opna.advance_ticks(497).unwrap();
    assert_eq!(opna.read_status(Bank::Extended) & 0x08, 0x08);
}
