use gpui::{
    App, AppContext, Context, Div, DragMoveEvent, EmptyView, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Render, StatefulInteractiveElement, Styled, Task, TitlebarOptions,
    Window, WindowBackgroundAppearance, WindowControlArea, WindowHandle, div, linear_color_stop,
    linear_gradient, px, relative, rgb, size,
};

use crate::chrome::{
    BODY, PANEL, RULE, WORKSPACE_FRAME, WORKSPACE_TITLEBAR_HEIGHT, configure_titlebar,
    window_options,
};

const SIDE_GUTTER: f32 = 34.;
const CAPTION_BUTTON_WIDTH: f32 = 150.;
const SPLITTER_WIDTH: f32 = 5.;
const MIN_SIDE_SHARE: f32 = 0.15;
const MAX_COMBINED_SIDE_SHARE: f32 = 0.70;

pub(crate) fn open(cx: &mut App) -> Task<gpui::Result<WindowHandle<Workspace>>> {
    let mut options = window_options(
        size(px(1220.), px(776.)),
        Some(size(px(900.), px(560.))),
        TitlebarOptions {
            title: Some(crate::APP_NAME.into()),
            appears_transparent: cfg!(target_os = "windows"),
            ..Default::default()
        },
        cx,
    );
    if cfg!(target_os = "windows") {
        options.window_background = WindowBackgroundAppearance::Transparent;
    }
    cx.open_window(options, |window, cx| {
        configure_titlebar(window, true);
        cx.new(|_| Workspace::new())
    })
}

pub(crate) struct Workspace {
    left_share: f32,
    right_share: f32,
}

#[derive(Clone, Copy)]
enum Side {
    Left,
    Right,
}

impl Workspace {
    fn new() -> Self {
        Self {
            left_share: 0.255,
            right_share: 0.265,
        }
    }

    fn resize_panel(&mut self, side: Side, pointer_x: f32, window_width: f32) -> bool {
        let content_width = window_width - 2. * SIDE_GUTTER;
        if content_width <= 0. {
            return false;
        }

        let edge_offset = SIDE_GUTTER + SPLITTER_WIDTH / 2.;
        let (width, share, other_share) = match side {
            Side::Left => (
                pointer_x - edge_offset,
                &mut self.left_share,
                self.right_share,
            ),
            Side::Right => (
                window_width - pointer_x - edge_offset,
                &mut self.right_share,
                self.left_share,
            ),
        };
        let max_share = (MAX_COMBINED_SIDE_SHARE - other_share).max(MIN_SIDE_SHARE);
        let next_share = (width / content_width).clamp(MIN_SIDE_SHARE, max_share);
        if (*share - next_share).abs() <= f32::EPSILON {
            return false;
        }
        *share = next_share;
        true
    }
}

fn titlebar() -> Div {
    div()
        .flex()
        .h(px(WORKSPACE_TITLEBAR_HEIGHT))
        .flex_shrink_0()
        .child(
            div()
                .flex_1()
                .h_full()
                .window_control_area(WindowControlArea::Drag),
        )
        // Leave this area transparent for the Windows caption buttons.
        .children(cfg!(target_os = "windows").then(|| {
            div()
                .w(px(CAPTION_BUTTON_WIDTH))
                .h_full()
                .flex_shrink_0()
                .flex()
                .children(
                    [
                        WindowControlArea::Min,
                        WindowControlArea::Max,
                        WindowControlArea::Close,
                    ]
                    .map(|area| div().h_full().flex_1().window_control_area(area)),
                )
        }))
}

impl Render for Workspace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .on_drag_move(
                cx.listener(|view, event: &DragMoveEvent<Side>, window, cx| {
                    if event.event.pressed_button == Some(MouseButton::Left)
                        && view.resize_panel(
                            *event.drag(cx),
                            event.event.position.x.into(),
                            window.viewport_size().width.into(),
                        )
                    {
                        cx.notify();
                    }
                }),
            )
            .child(frame_backdrop())
            .child(titlebar())
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .px(px(SIDE_GUTTER))
                    .pt(px(4.))
                    .child(panel(PANEL).w(relative(self.left_share)).flex_shrink_0())
                    .child(splitter(Side::Left))
                    .child(panel(BODY).flex_1().min_w_0())
                    .child(splitter(Side::Right))
                    .child(panel(PANEL).w(relative(self.right_share)).flex_shrink_0()),
            )
            .child(div().h(px(28.)).flex_shrink_0())
    }
}

fn splitter(side: Side) -> impl IntoElement {
    let id = match side {
        Side::Left => "left-panel-divider",
        Side::Right => "right-panel-divider",
    };
    div()
        .id(id)
        .w(px(SPLITTER_WIDTH))
        .h_full()
        .flex_shrink_0()
        .cursor_col_resize()
        .hover(|style| style.bg(rgb(RULE)))
        .on_drag(side, |_, _, _, cx| cx.new(|_| EmptyView))
}

fn frame_backdrop() -> Div {
    let frame = rgb(WORKSPACE_FRAME);
    let tint = rgb(0x31394e);
    let caption_width = if cfg!(target_os = "windows") {
        CAPTION_BUTTON_WIDTH
    } else {
        0.
    };

    div()
        .absolute()
        .inset_0()
        .flex()
        .flex_col()
        .child(
            div()
                .h(px(WORKSPACE_TITLEBAR_HEIGHT))
                .mr(px(caption_width))
                .flex_shrink_0()
                .bg(frame),
        )
        .child(div().flex_1().bg(frame))
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .w(relative(0.48))
                .h(px(250.))
                .flex()
                .child(
                    div()
                        .w(relative(0.16))
                        .h_full()
                        .flex_shrink_0()
                        .bg(linear_gradient(
                            90.,
                            linear_color_stop(frame, 0.),
                            linear_color_stop(tint, 1.),
                        )),
                )
                .child(div().flex_1().h_full().bg(linear_gradient(
                    90.,
                    linear_color_stop(tint, 0.),
                    linear_color_stop(frame, 1.),
                )))
                .child(div().absolute().inset_0().bg(linear_gradient(
                    180.,
                    linear_color_stop(frame.opacity(0.), 0.),
                    linear_color_stop(frame, 1.),
                ))),
        )
}

fn panel(background: u32) -> Div {
    div().h_full().rounded(px(9.)).bg(rgb(background))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dragging_keeps_the_opposite_panel_fixed_and_reserves_the_center() {
        let mut workspace = Workspace::new();

        assert!(workspace.resize_panel(Side::Left, 0., 1220.));
        assert_eq!(workspace.left_share, MIN_SIDE_SHARE);
        assert_eq!(workspace.right_share, 0.265);

        assert!(workspace.resize_panel(Side::Right, 0., 1220.));
        assert_eq!(workspace.left_share, MIN_SIDE_SHARE);
        let total = workspace.left_share + workspace.right_share;
        assert!((total - MAX_COMBINED_SIDE_SHARE).abs() < f32::EPSILON);

        assert!(!workspace.resize_panel(Side::Left, 1220., 1220.));
        assert_eq!(workspace.left_share, MIN_SIDE_SHARE);
    }
}
