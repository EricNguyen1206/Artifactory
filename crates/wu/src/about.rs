use crate::{
    channel::{AboutIcon, AboutView, Scope},
    registry::{Route, route},
    renderer, worker,
};
use anyhow::{Result, ensure};
use gpui::App;
use std::path::Path;
use wu_shell::about_window::{AboutFields, AboutPilot, AboutSnapshot, copy_to_clipboard};

pub(crate) fn about_route(ready: bool, mixed: bool) -> Route {
    route("about", ready, mixed)
}

pub(crate) fn init(cx: &mut App) {
    if std::env::var("WU_GPUI_NATIVE_B_ABOUT").as_deref() == Ok("1") {
        cx.set_global(AboutPilot {
            load,
            copy: Some(copy_to_clipboard),
        });
    }
}

struct Snapshot {
    scope: Scope,
    worker: worker::Snapshot,
}

fn load(scope: Scope, fields: AboutFields) -> Result<Box<dyn AboutSnapshot>> {
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    let package = checkout.join("ui/gpui-native").canonicalize()?;
    let profile = checkout.join("target/gpui-native-b-about");
    std::fs::create_dir_all(&profile)?;
    let worker = worker::snapshot(
        &profile,
        &package,
        scope,
        true,
        true,
        AboutView {
            icon_id: AboutIcon::Wu,
            headline: fields.headline,
            version: fields.version,
            commit: fields.commit,
        },
    )?;
    Ok(Box::new(Snapshot { scope, worker }))
}

impl AboutSnapshot for Snapshot {
    fn mount(&self, current: Scope, mixed: bool) -> Result<AboutFields> {
        ensure!(
            about_route(self.scope == current, mixed) == Route::Experimental,
            "About scope or copy control unavailable"
        );
        let view = renderer::mount_about(&self.worker.view, self.scope, current)?;
        Ok(AboutFields {
            headline: view.headline,
            version: view.version,
            commit: view.commit,
        })
    }

    fn finish(self: Box<Self>) -> Result<()> {
        self.worker.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpui_b_about() {
        assert_eq!(about_route(true, false), Route::Rust);
        assert_eq!(about_route(true, true), Route::Experimental);
        assert_eq!(about_route(false, true), Route::Rust);
    }

    #[test]
    fn gpui_b_about_mount() -> Result<()> {
        let scope = (1, 2, 1);
        for commit in [None, Some("15de3701".into())] {
            let view = AboutView {
                icon_id: AboutIcon::Wu,
                headline: "Wu 1.7.0 (debug)".into(),
                version: "1.7.0".into(),
                commit,
            };
            assert_eq!(renderer::mount_about(&view, scope, scope)?, view);
            assert!(renderer::mount_about(&view, scope, (1, 3, 1)).is_err());
            assert!(renderer::mount_about(&view, scope, (2, 2, 1)).is_err());
        }
        Ok(())
    }
}
