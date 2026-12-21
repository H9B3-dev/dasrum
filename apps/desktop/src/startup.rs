use std::time::Duration;

use gpui::{
    App, AppContext, Context, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent, Render,
    Styled, Task, TitlebarOptions, Window, WindowHandle, div, px, rgb, size,
};

use crate::{
    chrome::{BODY, FRAME, configure_titlebar, window_options},
    workspace,
};

const SPLASH_DURATION: Duration = Duration::from_millis(250);

pub(crate) fn open(cx: &mut App) -> Task<gpui::Result<WindowHandle<Startup>>> {
    let options = window_options(
        size(px(340.), px(454.)),
        None,
        TitlebarOptions::default(),
        cx,
    );
    cx.open_window(options, |window, cx| {
        configure_titlebar(window, false);
        cx.new(|cx| {
            let startup = Startup::new(cx);
            startup.focus.focus(window, cx);
            startup
        })
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Screen {
    Splash,
    Login,
}

pub(crate) struct Startup {
    focus: FocusHandle,
    screen: Screen,
    opening_preview: bool,
}

impl Startup {
    fn new(cx: &mut Context<Self>) -> Self {
        let timer = cx.background_executor().timer(SPLASH_DURATION);
        cx.spawn(async move |view, cx| {
            timer.await;
            let _ = view.update(cx, |view, cx| {
                view.screen = Screen::Login;
                cx.notify();
            });
        })
        .detach();

        Self {
            focus: cx.focus_handle(),
            screen: Screen::Splash,
            opening_preview: false,
        }
    }

    fn open_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen != Screen::Login || self.opening_preview {
            return;
        }

        self.opening_preview = true;
        let login_window = window.window_handle();
        let opening = workspace::open(cx);
        cx.spawn(async move |view, cx| match opening.await {
            Ok(workspace) => {
                let _ = workspace.update(cx, |_, window, _| window.activate_window());
                let _ = login_window.update(cx, |_, window, _| window.remove_window());
            }
            Err(error) => {
                eprintln!("미리보기 창을 열 수 없습니다. {error}");
                let _ = view.update(cx, |view, _| view.opening_preview = false);
            }
        })
        .detach();
    }
}

impl Render for Startup {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let background = match self.screen {
            Screen::Splash => BODY,
            Screen::Login => FRAME,
        };
        div()
            .size_full()
            .bg(rgb(background))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "enter" && event.keystroke.modifiers == Default::default()
                {
                    view.open_preview(window, cx);
                }
            }))
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext, TestAppContext};

    use super::*;

    #[gpui::test]
    fn startup_shows_splash_and_stays_on_login(cx: &mut TestAppContext) {
        let startup = cx.new(Startup::new);
        cx.run_until_parked();

        let tick = Duration::from_millis(1);
        cx.executor().advance_clock(SPLASH_DURATION - tick);
        cx.run_until_parked();
        assert_eq!(startup.read_with(cx, |view, _| view.screen), Screen::Splash);

        cx.executor().advance_clock(tick);
        cx.run_until_parked();
        assert_eq!(startup.read_with(cx, |view, _| view.screen), Screen::Login);

        cx.executor().advance_clock(Duration::from_secs(30));
        cx.run_until_parked();
        assert_eq!(startup.read_with(cx, |view, _| view.screen), Screen::Login);
    }
}
