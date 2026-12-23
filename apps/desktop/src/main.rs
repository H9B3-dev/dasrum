#![cfg_attr(all(target_os = "windows", not(test)), windows_subsystem = "windows")]

mod chrome;
mod startup;
mod workspace;

use gpui::{App, QuitMode};

const APP_NAME: &str = env!("CARGO_PKG_NAME");

fn main() {
    gpui_platform::application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(|cx: &mut App| {
            let window = startup::open(cx);

            cx.spawn(async move |cx| match window.await {
                Ok(window) => {
                    let _ = window.update(cx, |_, window, cx| {
                        if cfg!(target_os = "windows") {
                            window.activate_window();
                        }
                        cx.activate(true);
                    });
                }
                Err(error) => {
                    eprintln!("{APP_NAME} 창을 열 수 없습니다. {error}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });
}
