// SPDX-License-Identifier: GPL-3.0-only

pub mod backend;
pub mod updater;
mod window;

pub use window::Window;

/// Start the applet.
///
/// # Errors
/// Returns an error if the applet cannot start or run.
pub fn run() -> cosmic::iced::Result {
    cosmic::applet::run::<Window>(())
}
