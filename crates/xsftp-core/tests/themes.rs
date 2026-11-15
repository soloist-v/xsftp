use xsftp_core::{Core, Theme, ThemeTokens, DEFAULT_THEME_ID};

#[tokio::test]
async fn themes_start_in_dark_and_fall_back_without_losing_custom_themes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let core = Core::start(dir.path().join("data")).await.expect("core");
    assert_eq!(core.settings().await.unwrap().theme_id, DEFAULT_THEME_ID);
    assert_eq!(core.active_theme().await.unwrap().tokens, ThemeTokens::dark());
    let themes = core.themes().await.unwrap();
    assert_eq!(themes.len(), 2);
    for theme in themes {
        assert!(theme.builtin);
        assert!(matches!(theme.id.as_str(), "light" | "dark"));
        core.set_theme_id(&theme.id).await.unwrap();
        assert_eq!(core.active_theme().await.unwrap().id, theme.id);
    }

    let custom = Theme {
        id: "personal".into(),
        name: "Personal".into(),
        builtin: false,
        tokens: ThemeTokens { accent: "#123456".into(), ..ThemeTokens::light() },
    };
    core.save_theme(custom.clone()).await.unwrap();
    core.set_theme_id(&custom.id).await.unwrap();
    assert_eq!(core.active_theme().await.unwrap().tokens, custom.tokens);
    core.set_theme_id("missing-theme").await.unwrap();
    assert_eq!(core.active_theme().await.unwrap().id, DEFAULT_THEME_ID);
    assert_eq!(core.themes().await.unwrap().len(), 3);
}
