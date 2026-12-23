use super::*;

#[test]
fn packed_frames_decode_independently_and_fit_the_cropped_grid() {
    for pose in 0..FRAMES {
        let mut pixels = [0; WIDTH * HEIGHT];
        unpack(pose, &mut pixels);
        assert!(pixels.iter().any(|&v| v != 0), "empty frame {pose}");
        assert!(pixels[WIDTH * 96..].iter().all(|&v| v == 0));
    }
}

#[test]
fn dot_order_and_resampling_preserve_the_outline() {
    let mut pixels = [0; WIDTH * HEIGHT];
    pixels[0] = 15;
    pixels[WIDTH * 3 + 1] = 15;
    assert_eq!(cell(&pixels, 0, 0, 24), (0x81, 15));
    // At half scale each source dot covers a quarter of its target.
    assert_eq!(cell(&pixels, 0, 0, 12), (0x03, 4));
    pixels.fill(15);
    for h in 12..=100 {
        assert_eq!(cell(&pixels, 0, 0, h), (0xff, 15));
        assert_eq!(cell(&pixels, 4 * h - 1, h - 1, h), (0xff, 15));
    }
}

#[test]
fn skips_late_frames_and_clears_after_the_splash() {
    let start = Instant::now();
    let whale = Whale::Playing(start);
    let end = start + STEP * FRAMES as u32;
    assert_eq!(whale.sample(start), Some((0, Some(start + STEP))));
    assert_eq!(
        whale.sample(start + STEP * 71 - Duration::from_nanos(1)),
        Some((70, Some(start + STEP * 71)))
    );
    assert_eq!(
        whale.sample(end - Duration::from_nanos(1)),
        Some((FRAMES - 1, Some(end)))
    );
    assert_eq!(whale.sample(end), None);
    assert_eq!(whale.sample(end + Duration::from_secs(60)), None);
    assert_eq!(Whale::Still.sample(end), Some((APEX, None)));
}
