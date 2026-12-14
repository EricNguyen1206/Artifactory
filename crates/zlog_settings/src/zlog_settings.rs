//! # zlog_settings
use collections::HashMap;

use gpui::App;
use settings::{RegisterSetting, Settings, SettingsStore};

pub fn init(cx: &mut App) {
    cx.observe_global::<SettingsStore>(|cx| {
        let zlog_settings = ZlogSettings::get_global(cx);
        zlog::filter::refresh_from_settings(&zlog_settings.scopes);
    })
    .detach();
}

#[derive(Clone, Debug, RegisterSetting)]
pub struct ZlogSettings {
    /// A map of log scopes to the desired log level.
    /// Useful for filtering out noisy logs or enabling more verbose logging.
    ///
    /// Example: {"log": {"client": "warn"}}
    pub scopes: HashMap<String, String>,
}

impl Settings for ZlogSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        ZlogSettings {
            scopes: content.log.clone().unwrap(),
        }
    }
}

#[test]
fn scoped_levels_are_preserved_and_can_be_cleared() {
    let mut scopes = HashMap::default();
    scopes.insert("client".to_string(), "warn".to_string());
    scopes.insert("client::rpc".to_string(), "trace".to_string());
    let mut content = settings::SettingsContent {
        log: Some(scopes.clone()),
        ..Default::default()
    };
    assert_eq!(ZlogSettings::from_settings(&content).scopes, scopes);

    content.log = Some(HashMap::default());
    assert!(ZlogSettings::from_settings(&content).scopes.is_empty());
}
