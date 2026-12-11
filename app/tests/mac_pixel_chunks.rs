#[path = "../src/gui/ipc/pixel_chunks.rs"]
mod pixel_chunks;

use pixel_chunks::{ChunkBudget, ChunkGrant, FramePixels, VideoPixels, MAX_CHUNK};
use std::sync::Arc;

#[test]
fn a_frame_split_across_pixel_and_chunk_boundaries_is_reused() {
    let count = 129 * 129;
    let pixels: Vec<u32> = (0..count).map(|i| 0xff000000 | i as u32).collect();
    let bytes: Vec<u8> = pixels.iter().flat_map(|pixel| pixel.to_ne_bytes()).collect();
    let budget = ChunkBudget::new(bytes.len());
    let mut grant = ChunkGrant::<u32>::new(&budget, bytes.len()).unwrap();
    assert!(grant.push(bytes.len(), 0, &bytes[..3]));
    assert!(grant.push(bytes.len(), 3, &bytes[3..3 + MAX_CHUNK]));
    assert!(grant.push(bytes.len(), 3 + MAX_CHUNK, &bytes[3 + MAX_CHUNK..]));
    let frame: FramePixels = grant.finish(bytes.len()).unwrap();
    assert_eq!(frame.as_slice(), pixels);
    let allocation = frame.as_slice().as_ptr();
    drop(frame);

    // Repaint a smaller viewport into the same granted allocation.
    let next = 0x0031605au32;
    assert!(grant.push(4, 0, &next.to_ne_bytes()));
    let frame = grant.finish(4).unwrap();
    assert_eq!(frame.as_slice(), [next]);
    assert_eq!(frame.as_slice().as_ptr(), allocation);
    drop(frame);
    drop(grant);
    assert_eq!(budget.used(), 0);
}

#[test]
fn interleaved_frame_and_video_remain_charged_until_the_last_reader() {
    let budget = ChunkBudget::new(64);
    let mut frame = ChunkGrant::<u32>::new(&budget, 16).unwrap();
    let mut video = ChunkGrant::<u8>::new(&budget, 48).unwrap();
    assert_eq!(budget.used(), 64);

    let rgb = 0x00297ca5u32;
    let rgba = [0x12, 0x34, 0x56, 0xff, 0xaa, 0xbb, 0xcc, 0xff];
    assert!(video.push(8, 0, &rgba[..5]));
    assert!(frame.push(4, 0, &rgb.to_ne_bytes()));
    let displayed_frame = frame.finish(4).unwrap();
    assert!(video.push(8, 5, &rgba[5..]));
    let picture: VideoPixels = video.finish(8).unwrap();
    let displayed_video = Arc::new(picture);
    let second_reader = displayed_video.clone();
    drop((frame, video));
    assert_eq!(displayed_frame.as_slice(), [rgb]);
    assert_eq!(second_reader.as_slice(), rgba);
    assert_eq!(budget.used(), 64);
    drop(displayed_frame);
    assert_eq!(budget.used(), 48);
    drop(displayed_video);
    assert_eq!(budget.used(), 48);
    drop(second_reader);
    assert_eq!(budget.used(), 0);
}

#[test]
fn closing_a_tab_while_its_frame_is_arriving_releases_the_grant() {
    let budget = ChunkBudget::new(32);
    let mut closing_tab = ChunkGrant::<u32>::new(&budget, 32).unwrap();
    let first_pixel = 0x00297ca5u32;
    assert!(closing_tab.push(32, 0, &first_pixel.to_ne_bytes()));
    assert_eq!(budget.used(), 32);
    drop(closing_tab);
    assert_eq!(budget.used(), 0);

    let mut next_tab = ChunkGrant::<u32>::new(&budget, 32).unwrap();
    let next_pixels = [0x005417bcu32; 8];
    let bytes: Vec<u8> = next_pixels.iter().flat_map(|p| p.to_ne_bytes()).collect();
    assert!(next_tab.push(bytes.len(), 0, &bytes));
    let frame = next_tab.finish(bytes.len()).unwrap();
    assert_eq!(frame.as_slice(), next_pixels);
    drop((next_tab, frame));
    assert_eq!(budget.used(), 0);
}
