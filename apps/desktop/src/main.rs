#![cfg_attr(all(target_os = "windows", not(test)), windows_subsystem = "windows")]

mod chrome;
mod startup;
mod workspace;

use gpui::{App, QuitMode};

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
                    eprintln!("Dasrum 창을 열 수 없습니다. {error}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });
}
