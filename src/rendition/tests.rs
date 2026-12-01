use super::*;

fn backend(gpu: bool) -> Backend {
    Backend {
        ffmpeg: "ffmpeg".into(),
        gpu_decode: gpu,
        gpu_scale: gpu,
    }
}

fn config() -> Config {
    Config {
        backend: backend(true),
        source: Source {
            track: 1,
            width: 1920,
            height: 1080,
            fps: 60,
        },
        output: Output {
            track: 2,
            width: 640,
            height: 360,
            fps: 30,
            kbps: 1000,
        },
    }
}

fn sdr() -> SequenceHeader {
    SequenceHeader {
        profile: 0,
        max_width: 1920,
        max_height: 1080,
        bit_depth: 8,
        mono_chrome: false,
        subsampling_x: true,
        subsampling_y: true,
        color_primaries: 1,
        transfer_characteristics: 1,
        matrix_coefficients: 1,
        full_range: false,
        film_grain: false,
    }
}

#[test]
fn validates_config() {
    assert_eq!(config().validate(), Ok(()));
    let bad = |f: fn(&mut Config)| {
        let mut c = config();
        f(&mut c);
        c.validate().unwrap_err()
    };
    assert!(matches!(
        bad(|c| c.output.track = 1),
        Declined::InvalidConfig(_)
    ));
    assert!(matches!(
        bad(|c| c.output.width = 641),
        Declined::InvalidConfig(_)
    ));
    assert!(matches!(
        bad(|c| c.output.width = 3840),
        Declined::InvalidConfig(_)
    ));
    assert!(matches!(
        bad(|c| c.output.fps = 61),
        Declined::InvalidConfig(_)
    ));
    assert!(matches!(
        bad(|c| c.output.kbps = 0),
        Declined::InvalidConfig(_)
    ));
}

#[test]
fn accepts_only_sdr_8bit_420_with_declared_size() {
    let source = config().source;
    assert_eq!(check_source(&sdr(), source), Ok(()));
    let unspecified = SequenceHeader {
        color_primaries: 2,
        transfer_characteristics: 2,
        matrix_coefficients: 2,
        ..sdr()
    };
    assert_eq!(check_source(&unspecified, source), Ok(()));
    for (cp, tc, mc) in [(1, 16, 1), (1, 18, 1), (9, 1, 1), (1, 1, 9), (9, 14, 9)] {
        let h = SequenceHeader {
            color_primaries: cp,
            transfer_characteristics: tc,
            matrix_coefficients: mc,
            ..sdr()
        };
        assert_eq!(check_source(&h, source), Err(Declined::Hdr));
    }
    let ten_bit = SequenceHeader {
        bit_depth: 10,
        ..sdr()
    };
    assert!(matches!(
        check_source(&ten_bit, source),
        Err(Declined::UnsupportedFormat(_))
    ));
    let yuv444 = SequenceHeader {
        subsampling_x: false,
        subsampling_y: false,
        ..sdr()
    };
    assert!(matches!(
        check_source(&yuv444, source),
        Err(Declined::UnsupportedFormat(_))
    ));
    let linear = SequenceHeader {
        transfer_characteristics: 8,
        ..sdr()
    };
    assert!(matches!(
        check_source(&linear, source),
        Err(Declined::UnsupportedFormat(_))
    ));
    let small = SequenceHeader {
        max_width: 1280,
        ..sdr()
    };
    assert_eq!(
        check_source(&small, source),
        Err(Declined::DimensionsMismatch)
    );
}

#[test]
fn output_must_keep_colour() {
    let output = config().output;
    let out = SequenceHeader {
        max_width: 640,
        max_height: 360,
        ..sdr()
    };
    assert!(check_output(&out, &sdr(), output).is_ok());
    let relabelled = SequenceHeader {
        color_primaries: 2,
        ..out
    };
    assert!(check_output(&relabelled, &sdr(), output).is_err());
    assert!(
        check_output(
            &SequenceHeader {
                max_width: 1920,
                ..out
            },
            &sdr(),
            output
        )
        .is_err()
    );
}

#[test]
fn clock_extends_across_wrap_and_never_repeats() {
    let mut c = Clock::default();
    let first = c.extend(u32::MAX - 1000);
    assert_eq!(c.extend(1999) - first, 3000);
    let last = c.extend(4999);
    assert_eq!(c.extend(4999), last + 1, "repeated time still advances");
    assert_eq!(c.extend(1000), last + 2, "late time still advances");
    assert_eq!(c.extend(7999), last + 3000);
}

#[test]
fn ffmpeg_argv_is_exact() {
    let args = ffmpeg::args(&backend(true), &config().output, &sdr());
    let line = args.join(" ");
    assert!(line.contains("-hwaccel cuda -hwaccel_output_format cuda -c:v av1 -f ivf -i pipe:0"));
    let vf = &args[args.iter().position(|a| a == "-vf").unwrap() + 1];
    assert_eq!(
        vf,
        "select='isnan(prev_selected_pts)+gt(pts,prev_selected_pts)',\
         scale_cuda=640:360,\
         setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709"
    );
    assert!(line.contains("-c:v av1_nvenc -preset p4 -tune ull -rc cbr -b:v 1000k"));
    assert!(line.contains("-maxrate 1000k -bufsize 34k"));
    assert!(line.contains("-force_key_frames source"));
    assert!(line.ends_with("-f ivf pipe:1"));
    assert!(!line.contains("nobuffer"));

    let unspecified = SequenceHeader {
        color_primaries: 2,
        transfer_characteristics: 2,
        matrix_coefficients: 2,
        full_range: true,
        ..sdr()
    };
    let cpu = ffmpeg::args(&backend(false), &config().output, &unspecified).join(" ");
    assert!(cpu.contains("-c:v libdav1d -max_frame_delay 1 -f ivf"));
    assert!(cpu.contains("scale=640:360:flags=bicubic,format=nv12,setparams=range=pc -fps_mode passthrough -enc_time_base:v 1:30 -c:v av1_nvenc"));
    assert!(!cpu.contains("hwaccel"));
}

#[test]
fn allocation_policy() {
    // No viewers: keep the current rate so a first frame is still produced.
    assert_eq!(allocated_rate(0, 1000), None);
    assert_eq!(allocated_rate(600, 1000), Some(600));
    assert_eq!(allocated_rate(2000, 1000), Some(1000));
    assert_eq!(allocated_rate(10, 1000), Some(MIN_KBPS));
    assert_eq!(allocated_rate(10, 40), Some(40));
    // Small drifts do not restart the encoder; material ones and restoring do.
    assert!(!worth_switching(1000, 1000, 1000));
    assert!(!worth_switching(1000, 900, 1000));
    assert!(worth_switching(1000, 850, 1000));
    assert!(worth_switching(500, 600, 1000));
    assert!(worth_switching(950, 1000, 1000));
}

#[test]
fn inserts_sequence_header_after_temporal_delimiter() {
    let obu = Bytes::from_static(&[0x0a, 0x01, 0x00]);
    let delta = Bytes::from_static(&[0x12, 0x00, 0x32, 0x01, 0x10]);
    assert_eq!(
        &with_sequence_header(delta, &obu)[..],
        &[0x12, 0x00, 0x0a, 0x01, 0x00, 0x32, 0x01, 0x10]
    );
    let already = Bytes::from_static(&[0x12, 0x00, 0x0a, 0x01, 0x00, 0x32, 0x01, 0x10]);
    assert_eq!(with_sequence_header(already.clone(), &obu), already);
}

#[test]
fn encoder_queue_is_bounded_by_units_and_bytes() {
    let pipe = Pipe::default();
    // Cold start: up to the backlog in units.
    for _ in 0..240 {
        assert!(pipe.reserve(1000, 240));
    }
    assert!(!pipe.reserve(1000, 240));
    // After the first output only QUEUE units may wait.
    pipe.started.store(true, Relaxed);
    assert!(!pipe.reserve(1000, 240));
    for _ in 0..240 - QUEUE + 1 {
        pipe.release(1000);
    }
    assert!(pipe.reserve(1000, 240));
    // Bytes are capped however few units are queued.
    let big = Pipe::default();
    assert!(big.reserve(MAX_QUEUED_BYTES - 10, 240));
    assert!(!big.reserve(11, 240));
    assert!(big.reserve(10, 240));
}

#[test]
fn a_keyframe_survives_decimation_in_an_occupied_slot() {
    let mut previous = None;
    let actual: Vec<_> = [
        (0, false),
        (0, true),
        (0, true),
        (0, false),
        (1, false),
        (2, false),
        (4, true),
    ]
    .into_iter()
    .map(|(nominal, key)| {
        let next = output_slot(nominal, previous, key);
        previous = Some(next);
        next
    })
    .collect();
    assert_eq!(actual, [0, 1, 1, 1, 1, 2, 4]);
}
