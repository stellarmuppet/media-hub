//! Asserts the real-time callback kernels never allocate (design review
//! requirement: preallocated buffers + lock-free SPSC rings, no alloc/lock/IO).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use media_hub_audio::ring::SpscRing;
use media_hub_audio_pipewire::{
    rt_capture_interleaved, rt_content_interleaved, rt_fill_playback_interleaved,
};

struct CountingAllocator;

thread_local! {
    static ARMED: Cell<bool> = const { Cell::new(false) };
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
}

fn bump() {
    let _ = ARMED.try_with(|armed| {
        if armed.get() {
            let _ = ALLOCS.try_with(|count| count.set(count.get() + 1));
        }
    });
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        bump();
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        bump();
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        bump();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

fn arm(flag: bool) {
    ARMED.with(|armed| armed.set(flag));
    if flag {
        ALLOCS.with(|count| count.set(0));
    }
}

fn allocs() -> usize {
    ALLOCS.with(|count| count.get())
}

#[test]
fn rt_kernels_do_not_allocate() {
    let capture_ring = SpscRing::new(4096);
    let playback_ring = SpscRing::new(4096);
    let content_ring = SpscRing::new(4096);

    // Preallocate/warm everything before arming the counter.
    let mut capture_in = Vec::with_capacity(480 * 4);
    for _ in 0..480 {
        capture_in.extend_from_slice(&0.25_f32.to_le_bytes());
    }
    let mut content_in = Vec::with_capacity(480 * 2 * 4);
    for _ in 0..480 * 2 {
        content_in.extend_from_slice(&0.5_f32.to_le_bytes());
    }
    let mut playback_out = vec![0xAB_u8; 480 * 2 * 4];
    let warm = [0.0_f32; 2048];
    let _ = playback_ring.push_slice(&warm);
    let _ = rt_fill_playback_interleaved(&mut playback_out, 2, &playback_ring);
    playback_ring.clear();
    let _ = rt_capture_interleaved(&capture_in, 1, &capture_ring);
    capture_ring.clear();
    let _ = rt_content_interleaved(&content_in, 2, &content_ring);
    content_ring.clear();

    // Pre-seed the playback ring so the callback has data to render.
    let frame = 0.5_f32.to_le_bytes();
    for _ in 0..480 {
        let _ = playback_ring.try_push(f32::from_le_bytes(frame));
        let _ = playback_ring.try_push(f32::from_le_bytes(frame));
    }

    arm(true);
    let pushed = rt_capture_interleaved(&capture_in, 1, &capture_ring);
    let (frames, underruns) = rt_fill_playback_interleaved(&mut playback_out, 2, &playback_ring);
    let content = rt_content_interleaved(&content_in, 2, &content_ring);
    arm(false);

    assert_eq!(allocs(), 0, "real-time kernels must not allocate");
    assert_eq!(pushed, 480);
    assert_eq!(frames, 480);
    assert_eq!(underruns, 0);
    assert_eq!(content, 480);

    // Underrun path also allocates nothing and fills silence.
    arm(true);
    let (frames, underruns) = rt_fill_playback_interleaved(&mut playback_out, 2, &playback_ring);
    arm(false);
    assert_eq!(allocs(), 0, "underrun path must not allocate");
    assert_eq!((frames, underruns), (480, 480));
    assert!(playback_out.iter().all(|&b| b == 0));
}

#[test]
fn rt_kernels_roundtrip_audio_and_downmix() {
    let capture_ring = SpscRing::new(1024);
    let content_ring = SpscRing::new(1024);
    let playback_ring = SpscRing::new(1024);

    // Stereo capture is averaged to mono: (0.5 + -0.25) / 2 = 0.125.
    let mut cap_bytes = Vec::new();
    for _ in 0..10 {
        cap_bytes.extend_from_slice(&0.5_f32.to_le_bytes());
        cap_bytes.extend_from_slice(&(-0.25_f32).to_le_bytes());
    }
    assert_eq!(rt_capture_interleaved(&cap_bytes, 2, &capture_ring), 10);
    assert_eq!(capture_ring.len(), 10);
    for _ in 0..10 {
        assert!((capture_ring.try_pop().unwrap() - 0.125).abs() < 1e-6);
    }

    // Mono content is duplicated to stereo.
    let mut mono_bytes = Vec::new();
    for _ in 0..4 {
        mono_bytes.extend_from_slice(&0.25_f32.to_le_bytes());
    }
    assert_eq!(rt_content_interleaved(&mono_bytes, 1, &content_ring), 4);
    assert_eq!(content_ring.len(), 8);
    assert_eq!(content_ring.try_pop(), Some(0.25));
    assert_eq!(content_ring.try_pop(), Some(0.25));

    // Playback fills from the stereo ring and silence-fills underruns.
    for _ in 0..2 {
        let _ = playback_ring.try_push(0.1);
        let _ = playback_ring.try_push(-0.1);
    }
    let mut out = vec![0xFF_u8; 4 * 2 * 4];
    let (frames, underruns) = rt_fill_playback_interleaved(&mut out, 2, &playback_ring);
    assert_eq!(frames, 4);
    assert_eq!(underruns, 2);
    let sample = |i: usize| f32::from_le_bytes(out[i * 4..i * 4 + 4].try_into().unwrap());
    assert!((sample(0) - 0.1).abs() < 1e-6);
    assert!((sample(1) + 0.1).abs() < 1e-6);
    assert!((sample(2) - 0.1).abs() < 1e-6);
    assert!((sample(3) + 0.1).abs() < 1e-6);
    assert_eq!(sample(4), 0.0);
    assert_eq!(sample(5), 0.0);
}
