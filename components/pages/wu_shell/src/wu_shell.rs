mod about_window;
#[cfg(not(target_os = "windows"))]
mod cli;
#[cfg(target_os = "macos")]
pub mod move_to_applications;
pub mod notifications;
mod open_url_modal;
pub mod prompts;
mod quick_action_bar;

pub use about_window::{AboutDetails, open_about_window, open_about_with_status};
#[cfg(not(target_os = "windows"))]
pub use cli::CliInstallation;
pub use open_url_modal::OpenUrlModal;
pub use quick_action_bar::QuickActionBar;
