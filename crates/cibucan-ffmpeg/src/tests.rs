use super::*;

fn refused(config: FfmpegConfig) -> String {
    match FfmpegConverter::try_from(config) {
        Ok(_) => String::new(),
        Err(refused) => refused.message().to_string(),
    }
}

#[test]
fn hardware_is_automatic_off_or_a_device_and_bounds_name_devices() {
    let with = |hardware: &str| FfmpegConfig {
        hardware: hardware.to_string(),
        mode: Some("command".to_string()),
        ..FfmpegConfig::default()
    };
    for good in [
        "automatic",
        "off",
        "cuda:0",
        "vaapi:/dev/dri/renderD128",
        "videotoolbox",
        "mf",
    ] {
        assert_eq!(refused(with(good)), "", "{good}");
    }
    assert!(refused(with("gpu")).starts_with("`hardware` is `automatic`, `off` or a device's id"));
    let bounded = FfmpegConfig {
        devices: vec![DeviceBound {
            device: "cuda".to_string(),
            at_once: Some(2),
        }],
        ..with("automatic")
    };
    assert_eq!(refused(bounded), "`cuda` is not a device's id");
    let converter = FfmpegConverter::new(with("cuda:1"));
    assert_eq!(
        converter.inner.choice,
        Choice::Only(Hardware::of("cuda:1").expect("a device"))
    );
    assert!(!FfmpegConverter::new(with("off")).inner.settings.system);
}

#[test]
fn how_a_conversion_is_run_is_one_of_three_and_what_is_not_there_is_said() {
    let asked = |mode: Option<&str>, worker: Option<&str>| {
        FfmpegConverter::try_from(FfmpegConfig {
            mode: mode.map(str::to_string),
            worker: worker.map(str::to_string),
            ..FfmpegConfig::default()
        })
        .map(|converter| converter.mode())
        .map_err(|refused| refused.message().to_string())
    };
    assert_eq!(asked(Some("command"), None), Ok("command"));
    assert_eq!(
        asked(Some("thread"), None),
        Err("`mode` is `worker`, `library` or `command`".to_string())
    );
    if HAS_LIBRARY {
        let this = std::env::current_exe().expect("this test is a program");
        let this = this.to_string_lossy();
        // Any program there is will do for one that is named.
        assert_eq!(asked(Some("worker"), Some(&this)), Ok("worker"));
        assert_eq!(
            asked(None, Some("/nonexistent/worker")),
            Err("the worker's program is not there: /nonexistent/worker".to_string())
        );
    } else {
        for mode in ["worker", "library"] {
            let refused = asked(Some(mode), None).expect_err("there are no libraries");
            assert!(
                refused.contains("needs a build with FFmpeg's libraries"),
                "{refused}"
            );
        }
        assert_eq!(asked(None, Some("/nonexistent/worker")), Ok("none"));
    }
    if IN_PROCESS {
        assert_eq!(asked(Some("library"), None), Ok("library"));
    }
}

#[test]
fn with_no_ffmpeg_there_is_no_ability_and_why_is_said() {
    let converter = FfmpegConverter::new(FfmpegConfig {
        ffmpeg: "/nonexistent/ffmpeg".to_string(),
        mode: Some("command".to_string()),
        ..FfmpegConfig::default()
    });
    let abilities = converter.abilities().expect("an answer");
    assert!(abilities.abilities.is_empty());
    let why = abilities.why.expect("why there are none");
    assert!(why.contains("/nonexistent/ffmpeg"), "{why}");
    let spec = Spec {
        from: "video/mp2t".to_string(),
        to: "video/mp4".to_string(),
        ..Spec::default()
    };
    let refused = converter.open(spec).expect_err("there is no such program");
    assert_eq!(
        refused.status,
        cibucan_media::guatiao::Status::GUATIAO_ERR_NOT_FOUND
    );
    assert_eq!(converter.running(), 0);
    assert_eq!(converter.notices().expect("an answer"), Vec::new());
}

#[test]
fn a_session_says_its_output_as_a_format_with_codecs_and_its_properties() {
    let output = StreamInfo {
        container: Some(container::MP4.to_string()),
        video_codec: Some(codec::H264.to_string()),
        audio_codec: Some(codec::AAC.to_string()),
        width: Some(1280),
        height: Some(720),
        interlaced: Some(false),
        ..StreamInfo::default()
    };
    let info = session_info(&output, "cuda:0");
    assert_eq!(info.output.format, "video/mp4; codecs=\"avc1,mp4a.40.2\"");
    assert_eq!(info.output.properties.get(property::HEIGHT), Some(720));
    assert_eq!(info.output.properties.get(property::INTERLACED), Some(0));
    assert_eq!(info.device.as_deref(), Some("cuda:0"));
    let sound = StreamInfo {
        container: Some(container::ADTS.to_string()),
        audio_codec: Some(codec::AAC.to_string()),
        has_video: Some(false),
        ..StreamInfo::default()
    };
    assert_eq!(
        session_info(&sound, SOFTWARE).output.format,
        "audio/aac; codecs=mp4a.40.2"
    );
}
