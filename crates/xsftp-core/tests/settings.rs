use xsftp_core::Core;

#[tokio::test]
async fn language_preferences_default_to_system_and_survive_reopening_the_database() {
    let directory = tempfile::tempdir().unwrap();
    let core = Core::start(directory.path().to_path_buf()).await.unwrap();
    let mut settings = core.settings().await.unwrap();
    assert_eq!(settings.language, "system");
    let original_theme = settings.theme_id.clone();
    for language in ["zh-CN", "en", "ja", "ko", "fr", "es", "system"] {
        settings.language = language.into();
        core.update_settings(&settings).await.unwrap();
        let reopened = Core::start(directory.path().to_path_buf()).await.unwrap();
        let loaded = reopened.settings().await.unwrap();
        assert_eq!(loaded.language, language);
        assert_eq!(loaded.theme_id, original_theme);
        assert_eq!(loaded.concurrent_transfers, settings.concurrent_transfers);
    }
}
