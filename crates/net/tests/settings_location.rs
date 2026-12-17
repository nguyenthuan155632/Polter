//! Where the settings file lives by default. Its own test binary, because it changes the
//! environment.

use std::path::PathBuf;

use polter_net::settings;

#[test]
fn default_location_follows_the_system_rules() {
    std::env::remove_var(settings::settings_path_env_var());
    std::env::set_var("HOME", "/home/someone");
    #[cfg(target_os = "linux")]
    {
        std::env::set_var("XDG_CONFIG_HOME", "/srv/conf");
        assert_eq!(
            settings::default_path(),
            PathBuf::from("/srv/conf/polter/settings.json")
        );
        std::env::set_var("XDG_CONFIG_HOME", "relative/conf");
        assert_eq!(
            settings::default_path(),
            PathBuf::from("/home/someone/.config/polter/settings.json")
        );
        std::env::remove_var("XDG_CONFIG_HOME");
        assert_eq!(
            settings::default_path(),
            PathBuf::from("/home/someone/.config/polter/settings.json")
        );
    }
    #[cfg(target_os = "macos")]
    assert_eq!(
        settings::default_path(),
        PathBuf::from("/home/someone/Library/Application Support/Polter/settings.json")
    );
    #[cfg(target_os = "windows")]
    assert!(settings::default_path().ends_with("Polter\\settings.json"));
    std::env::set_var(settings::settings_path_env_var(), "/tmp/x/s.json");
    assert_eq!(settings::default_path(), PathBuf::from("/tmp/x/s.json"));
}
