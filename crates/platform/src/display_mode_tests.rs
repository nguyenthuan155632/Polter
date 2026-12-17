use super::*;

fn m(w: i64, h: i64, pw: i64, ph: i64, r: f64) -> ScreenMode {
    ScreenMode::new(w, h, pw, ph, r)
}

// Port of DropTargetTests.testCompatibleDisplayModesFilteringAndDedup.
#[test]
fn compatible_display_modes_filtering_and_dedup() {
    let current = m(1920, 1080, 3840, 2160, 120.0);
    let candidates = vec![
        (m(1920, 1080, 3840, 2160, 60.0), true),
        (m(1920, 1080, 1920, 1080, 60.0), true),
        (m(1920, 1080, 1920, 1080, 120.0), true),
        (m(2560, 1440, 5120, 2880, 30.0), true),
        (m(1280, 720, 1280, 720, 60.0), false),
        (m(1000, 500, 1500, 750, 60.0), true),
        (m(1440, 900, 2880, 1800, 60.0), true),
    ];
    let modes = ScreenMode::matching_modes(&current, &candidates, false);
    assert_eq!(
        modes,
        vec![[1920, 1080, 2], [1920, 1080, 1], [1440, 900, 2]]
    );

    let swapped = ScreenMode::matching_modes(&current, &candidates, true);
    assert_eq!(
        swapped,
        vec![[1080, 1920, 2], [1080, 1920, 1], [900, 1440, 2]]
    );

    assert!(ScreenMode::rate_fits(0.0, 0.0));
    assert!(ScreenMode::rate_fits(60.0, 0.0));
    assert!(!ScreenMode::rate_fits(30.0, 0.0));
}

#[test]
fn refresh_rate_floor_follows_current_rate_up_to_60() {
    // A 30 Hz display accepts 30 Hz and anything above 29.9 Hz.
    assert!(ScreenMode::rate_fits(30.0, 30.0));
    assert!(ScreenMode::rate_fits(29.95, 30.0));
    assert!(!ScreenMode::rate_fits(29.8, 30.0));
    // A 120 Hz display still accepts 60 Hz modes but not 50 Hz.
    assert!(ScreenMode::rate_fits(59.94, 120.0));
    assert!(!ScreenMode::rate_fits(50.0, 120.0));
    assert!(ScreenMode::rate_fits(120.05, 120.0));
}

#[test]
fn current_mode_is_first_even_when_not_usable_and_fractional_current_is_skipped() {
    let current = m(1512, 982, 3024, 1964, 120.0);
    let modes = ScreenMode::matching_modes(&current, &[], false);
    assert_eq!(modes, vec![[1512, 982, 2]]);
    let fractional = m(1000, 500, 1500, 750, 60.0);
    assert!(ScreenMode::matching_modes(&fractional, &[], false).is_empty());
}

#[test]
fn matching_returns_current_when_it_fits() {
    let current = m(1920, 1080, 3840, 2160, 60.0);
    let choice = ScreenMode::matching_choice(&current, &[], 1920, 1080, true, false);
    assert_eq!(choice, Some(ModeChoice::Current));
    // Same size at 1x does not fit a 2x current mode.
    let choice = ScreenMode::matching_choice(&current, &[], 1920, 1080, false, false);
    assert_eq!(choice, None);
}

#[test]
fn matching_prefers_same_rate_then_closest_compatible_rate() {
    let current = m(1512, 982, 3024, 1964, 120.0);
    let candidates = vec![
        (m(1280, 800, 2560, 1600, 60.0), true),
        (m(1280, 800, 2560, 1600, 100.0), true),
        (m(1280, 800, 2560, 1600, 120.0), false),
        (m(1280, 800, 2560, 1600, 119.98), true),
        (m(1280, 800, 1280, 800, 120.0), true),
    ];
    let choice = ScreenMode::matching_choice(&current, &candidates, 1280, 800, true, false);
    assert_eq!(choice, Some(ModeChoice::Candidate(3)));

    let without_same = &candidates[..3];
    let choice = ScreenMode::matching_choice(&current, without_same, 1280, 800, true, false);
    assert_eq!(choice, Some(ModeChoice::Candidate(1)));

    let choice = ScreenMode::matching_choice(&current, &candidates, 1280, 800, false, false);
    assert_eq!(choice, Some(ModeChoice::Candidate(4)));
}

#[test]
fn matching_ties_keep_the_first_and_rejects_slow_rates() {
    let current = m(1920, 1080, 1920, 1080, 0.0);
    let candidates = vec![
        (m(1280, 720, 1280, 720, 30.0), true),
        (m(1280, 720, 1280, 720, 75.0), true),
        (m(1280, 720, 1280, 720, 45.0), true),
    ];
    // Unspecified current rate prefers 60 Hz; 30 and 45 Hz fail the 59.9 Hz floor.
    let choice = ScreenMode::matching_choice(&current, &candidates, 1280, 720, false, false);
    assert_eq!(choice, Some(ModeChoice::Candidate(1)));

    let current = m(1920, 1080, 1920, 1080, 60.0);
    let candidates = vec![
        (m(1280, 720, 1280, 720, 50.0), true),
        (m(1280, 720, 1280, 720, 70.0), true),
        (m(1280, 720, 1280, 720, 50.0), true),
    ];
    // 70 Hz is the only rate at or above the 59.9 Hz floor.
    let choice = ScreenMode::matching_choice(&current, &candidates, 1280, 720, false, false);
    assert_eq!(choice, Some(ModeChoice::Candidate(1)));

    let current = m(1920, 1080, 1920, 1080, 60.0);
    let candidates = vec![
        (m(1280, 720, 1280, 720, 75.0), true),
        (m(1280, 720, 1280, 720, 45.0), true),
        (m(1280, 720, 1280, 720, 75.0), true),
    ];
    let choice = ScreenMode::matching_choice(&current, &candidates, 1280, 720, false, false);
    assert_eq!(choice, Some(ModeChoice::Candidate(0)));
}

#[test]
fn matching_swaps_requested_axes_on_rotated_displays() {
    let current = m(1920, 1080, 1920, 1080, 60.0);
    let candidates = vec![(m(1280, 720, 1280, 720, 60.0), true)];
    // A portrait viewer asks for 720 x 1280 on a display rotated by 90 degrees.
    let choice = ScreenMode::matching_choice(&current, &candidates, 720, 1280, false, true);
    assert_eq!(choice, Some(ModeChoice::Candidate(0)));
    let choice = ScreenMode::matching_choice(&current, &candidates, 720, 1280, false, false);
    assert_eq!(choice, None);
}

#[test]
fn swaps_axes_only_for_rotated_non_square_modes() {
    assert!(ScreenMode::swaps_axes_for_size(1080.0, 1920.0, 1920, 1080));
    assert!(!ScreenMode::swaps_axes_for_size(1920.0, 1080.0, 1920, 1080));
    assert!(!ScreenMode::swaps_axes_for_size(1000.0, 1000.0, 1000, 1000));
    assert!(ScreenMode::swaps_axes_for_size(1080.9, 1920.2, 1920, 1080));
}

#[test]
fn matches_and_restored_index() {
    let mut saved = m(1920, 1080, 3840, 2160, 60.0);
    saved.id = 7;
    assert!(saved.matches(&m(1920, 1080, 3840, 2160, 60.005)));
    assert!(!saved.matches(&m(1920, 1080, 3840, 2160, 60.02)));
    assert!(!saved.matches(&m(1920, 1080, 1920, 1080, 60.0)));

    let mut a = m(1920, 1080, 3840, 2160, 60.0);
    a.id = 3;
    let mut b = m(1920, 1080, 3840, 2160, 60.0);
    b.id = 7;
    let c = m(1280, 720, 1280, 720, 60.0);
    assert_eq!(saved.restored_index(&[c, a, b]), Some(2));
    assert_eq!(saved.restored_index(&[c, a]), Some(1));
    assert_eq!(saved.restored_index(&[c]), None);
}

#[test]
fn from_dictionary_requires_a_32_bit_id() {
    assert!(ScreenMode::from_dictionary(5, 1, 1, 1, 1, 60.0).is_some());
    assert!(ScreenMode::from_dictionary(i64::from(i32::MAX) + 1, 1, 1, 1, 1, 60.0).is_none());
    assert!(ScreenMode::from_dictionary(i64::from(i32::MIN), 1, 1, 1, 1, 60.0).is_some());
}
