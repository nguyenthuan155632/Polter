//! HEVC level resolution and capture size fitting.

use polter_media::{fitted_pixel_size, resolve_hevc_limits, CaptureLimits};

fn level(id: i64) -> CaptureLimits {
    CaptureLimits::hevc_level(id).expect("known level")
}

#[test]
fn verified_client_level_overrides_conservative_sdp_level_93() {
    let fmtp = "level-id=93;profile-id=1;tier-flag=0;tx-mode=SRST";
    let clamped = resolve_hevc_limits(fmtp, None);
    assert_eq!(clamped.max_blocks_per_frame, level(93).max_blocks_per_frame);
    let clamped_size = fitted_pixel_size(2940, 1912, 60, clamped, None);
    assert_eq!(clamped_size.0, 922);
    assert_eq!(clamped_size.1, 598);

    let upgraded = resolve_hevc_limits(fmtp, Some(153));
    assert_eq!(
        upgraded.max_blocks_per_frame,
        level(153).max_blocks_per_frame
    );
    assert_eq!(
        upgraded.max_blocks_per_second,
        level(153).max_blocks_per_second
    );
    let full_size = fitted_pixel_size(2940, 1912, 60, upgraded, None);
    assert_eq!(full_size.0, 2940);
    assert_eq!(full_size.1, 1912);
}

#[test]
fn resolve_hevc_limits_prefers_higher_of_sdp_and_client_level_and_ignores_invalid() {
    let higher_sdp = resolve_hevc_limits("level-id=180;profile-id=1", Some(153));
    assert_eq!(
        higher_sdp.max_blocks_per_frame,
        level(180).max_blocks_per_frame
    );

    let invalid_client = resolve_hevc_limits("level-id=93;profile-id=1", Some(999));
    assert_eq!(
        invalid_client.max_blocks_per_frame,
        level(93).max_blocks_per_frame
    );

    let missing_sdp = resolve_hevc_limits("", Some(123));
    assert_eq!(
        missing_sdp.max_blocks_per_frame,
        level(123).max_blocks_per_frame
    );
    assert_eq!(
        missing_sdp.max_blocks_per_second,
        level(123).max_blocks_per_second
    );
}

#[test]
fn fitted_pixel_size_respects_viewport_max_size() {
    let level6 = level(183);

    // 5K HiDPI (5120x2880) downscaled to 3840x1600 ultrawide -> exact 16:9 fit 2816x1584
    let ultrawide = fitted_pixel_size(5120, 2880, 60, level6, Some((3840, 1600)));
    assert_eq!(ultrawide, (2816, 1584));

    // Preserves source 16:9 ratio when both viewport cap and HEVC level 5.0 (150) apply
    let level5 = level(150);
    let combined = fitted_pixel_size(5120, 2880, 60, level5, Some((3840, 1600)));
    assert_eq!(combined, (2784, 1566));

    // 5K HiDPI downscaled to 4K (3840x2160) -> exact 3840x2160
    let four_k = fitted_pixel_size(5120, 2880, 60, level6, Some((3840, 2160)));
    assert_eq!(four_k, (3840, 2160));

    // Exact match -> no downscale
    let exact = fitted_pixel_size(5120, 2880, 60, level6, Some((5120, 2880)));
    assert_eq!(exact, (5120, 2880));

    // Smaller source -> never upscales
    let no_upscale = fitted_pixel_size(2560, 1440, 60, level6, Some((3840, 2160)));
    assert_eq!(no_upscale, (2560, 1440));

    // No maximum size -> the source size is kept
    let uncapped = fitted_pixel_size(5120, 2880, 60, level6, None);
    assert_eq!(uncapped, (5120, 2880));
}
