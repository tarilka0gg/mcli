use super::*;
use crate::core::art::load_embedded_picture;
use crate::core::audio::AudioEngine;
use crate::core::library::inspect_file;
use crate::core::types::{AudioCommand, AudioEvent, TransportState};
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const FRAME_SAMPLES: usize = 2400;
const TOTAL_SAMPLES: usize = 16 * FRAME_SAMPLES;

fn sample(index: usize, bits: u8) -> i32 {
    let value = (index % 30_001) as i32 - 15_000;
    if bits == 24 { (value << 8) + 37 } else { value }
}

fn crc(bytes: &[u8], high_bit: u16, polynomial: u16) -> u16 {
    let mut remainder = 0u16;
    for &byte in bytes {
        remainder ^= u16::from(byte) << (high_bit.trailing_zeros() - 7);
        for _ in 0..8 {
            let carries = remainder & high_bit != 0;
            remainder <<= 1;
            if carries {
                remainder ^= polynomial;
            }
        }
    }
    remainder & (high_bit | (high_bit - 1))
}

fn flac_fixture(rate: u32, bits: u8) -> Vec<u8> {
    fn metadata(file: &mut Vec<u8>, kind: u8, data: &[u8]) {
        file.push(kind);
        file.extend_from_slice(&(data.len() as u32).to_be_bytes()[1..]);
        file.extend_from_slice(data);
    }

    let mut flac = b"fLaC".to_vec();
    let mut stream_info = [0; 34];
    let block_size = (FRAME_SAMPLES as u16).to_be_bytes();
    stream_info[..2].copy_from_slice(&block_size);
    stream_info[2..4].copy_from_slice(&block_size);
    let properties = (u64::from(rate) << 44) | (u64::from(bits - 1) << 36) | TOTAL_SAMPLES as u64;
    stream_info[10..18].copy_from_slice(&properties.to_be_bytes());
    metadata(&mut flac, 0, &stream_info);

    let mut comments = vec![0; 4]; // Empty vendor.
    comments.extend_from_slice(&2u32.to_le_bytes());
    for tag in [b"TITLE=Tagged fixture".as_slice(), b"ARTIST=Test artist"] {
        comments.extend_from_slice(&(tag.len() as u32).to_le_bytes());
        comments.extend_from_slice(tag);
    }
    metadata(&mut flac, 4, &comments);

    let mut png = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 3)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    let mut picture = 3u32.to_be_bytes().to_vec(); // Front cover.
    picture.extend_from_slice(&9u32.to_be_bytes());
    picture.extend_from_slice(b"image/png");
    for field in [0u32, 2, 3, 24, 0, png.len() as u32] {
        picture.extend_from_slice(&field.to_be_bytes());
    }
    picture.extend_from_slice(&png);
    metadata(&mut flac, 0x80 | 6, &picture);

    for frame in 0..TOTAL_SAMPLES / FRAME_SAMPLES {
        let start = flac.len();
        flac.extend_from_slice(&[0xff, 0xf8, 0x70, 0x00, frame as u8]);
        flac.extend_from_slice(&((FRAME_SAMPLES - 1) as u16).to_be_bytes());
        flac.push(crc(&flac[start..], 0x80, 0x07) as u8);
        flac.push(0x02); // Mono verbatim subframe.
        for index in frame * FRAME_SAMPLES..(frame + 1) * FRAME_SAMPLES {
            flac.extend_from_slice(&sample(index, bits).to_be_bytes()[4 - usize::from(bits / 8)..]);
        }
        flac.extend_from_slice(&crc(&flac[start..], 0x8000, 0x8005).to_be_bytes());
    }
    flac
}

struct Fixture(PathBuf);

impl Fixture {
    fn new(rate: u32, bits: u8) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "music-cli-flac-{}-{}.flac",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&path, flac_fixture(rate, bits)).unwrap();
        Self(path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn decodes_tagged_16_and_24_bit_flac_and_seeks_to_the_right_samples() {
    for (rate, bits) in [(48_000, 16), (96_000, 24)] {
        let file = Fixture::new(rate, bits);
        let metadata = inspect_file(&file.0, &Default::default()).unwrap();
        let duration = TOTAL_SAMPLES as u64 * 1000 / u64::from(rate);
        assert_eq!(metadata.duration_ms, Some(duration));
        assert_eq!(metadata.sample_rate, Some(rate));
        assert_eq!(metadata.bit_depth, Some(bits));
        assert_eq!(metadata.title, "Tagged fixture");
        assert_eq!(metadata.artist, "Test artist");
        let cover = load_embedded_picture(&file.0).unwrap();
        assert_eq!((cover.width(), cover.height()), (2, 3));

        let playable = Playable::from(&metadata);
        let mut decoder = TrackDecoder::open(&playable, rate, 1).unwrap();
        assert!(decoder.capabilities().seekable);
        assert_eq!(decoder.capabilities().duration_ms, Some(duration));

        for target in [0, 1, duration / 2 + 11, duration + 100, 4] {
            let position = target.min(duration - 1);
            assert_eq!(decoder.seek_ms(target).unwrap(), position);
            let start = position as usize * rate as usize / 1000;
            let scale = (1u32 << (bits - 1)) as f32;
            let mut frames = 0;
            for _ in 0..=TOTAL_SAMPLES.div_ceil(BLOCK_FRAMES) {
                match decoder.next_block(7) {
                    DecodeStep::Block(block) => {
                        assert_eq!(block.generation, 7);
                        if frames == 0 {
                            assert_eq!(block.start_ms, position);
                        }
                        for &value in &block.samples[..block.valid_frames] {
                            assert_eq!(value, sample(start + frames, bits) as f32 / scale);
                            frames += 1;
                        }
                    }
                    DecodeStep::Eof => break,
                    DecodeStep::Error(error) => panic!("FLAC decode: {error}"),
                }
            }
            assert_eq!(frames, TOTAL_SAMPLES - start);
            assert!(matches!(decoder.next_block(7), DecodeStep::Eof));
        }
    }
}

#[test]
fn paused_flac_can_seek_again_after_decoding_eof_and_ends_once() {
    let file = Fixture::new(48_000, 16);
    let metadata = inspect_file(&file.0, &Default::default()).unwrap();
    let (audio, mut pull) = AudioEngine::for_stream_test();
    audio
        .cmd_tx
        .send(AudioCommand::Open {
            playable: Playable::from(&metadata),
            autoplay: false,
            resume_ms: Some(790),
            request_id: 7,
            stream_open: None,
        })
        .unwrap();
    let wait = |predicate: fn(AudioEvent) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let event = audio.evt_rx.recv_deadline(deadline).unwrap();
            if predicate(event) {
                break;
            }
        }
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    while audio.snapshot().state != TransportState::Paused {
        assert!(Instant::now() < deadline, "never paused");
        std::thread::sleep(Duration::from_millis(2));
    }
    // Let the control thread queue the entire remaining tail and its EOF marker.
    std::thread::sleep(Duration::from_millis(50));
    audio
        .cmd_tx
        .send(AudioCommand::Seek {
            target_ms: 785,
            request_id: 8,
        })
        .unwrap();
    wait(|event| {
        matches!(
            event,
            AudioEvent::SeekCompleted {
                request_id: 8,
                actual_ms: 785
            }
        )
    });
    audio.cmd_tx.send(AudioCommand::SetPaused(false)).unwrap();

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut frames = 0;
    loop {
        assert!(
            Instant::now() < deadline,
            "EOF marker never reached the output"
        );
        if let Some(block) = pull() {
            if block.is_track_end {
                break;
            }
            if frames == 0 {
                assert_eq!(block.start_ms, 785);
            }
            frames += block.valid_frames;
        } else {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    assert_eq!(frames, 15 * 48);
    wait(|event| matches!(event, AudioEvent::Ended { request_id: 7, .. }));
    assert!(
        audio
            .evt_rx
            .recv_timeout(Duration::from_millis(50))
            .is_err()
    );
    assert!(pull().is_none());
}
