//! 光标上方的短暂中 / 英状态提示窗：点击穿透、不抢焦点、置顶的分层小浮窗。
//! 优先贴光标正上方（靠显示器工作区顶边放不下时自动翻到下方），约 900 ms 后自动收起；
//! 缺省走青简渲染器适配当前主题与深浅色，`renderer = "system"` 时回退 GDI。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use windows::Win32::Foundation::{E_INVALIDARG, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetDC, ReleaseDC, SetBkMode, TRANSPARENT};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HTTRANSPARENT, HWND_TOPMOST, KillTimer,
    MA_NOACTIVATE, SW_HIDE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetTimer,
    SetWindowPos, ShowWindow, WM_MOUSEACTIVATE, WM_NCHITTEST, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{Error, PCWSTR, Result, w};

use qingjian_platform::Appearance;

use super::candidates::resolve_dark;
use super::candidates::theme::Theme;
use super::candidates::view;
use super::layered::{self, Layered};
use super::monitor;
use super::painter::SharedPainter;
use super::status::fullscreen;
use super::window_class::WindowClass;
use crate::dispatch::CaretIndicatorView;

const CLASS_NAME: PCWSTR = w!("QingjianCaretIndicator");
static CLASS: WindowClass = WindowClass::new();

/// 自动收起定时器的编号与停留时长（毫秒，对齐 macOS 提示窗 0.9 秒）。
const AUTO_HIDE_TIMER_ID: usize = 1;
const AUTO_HIDE_MS: u32 = 900;

/// 徽标与光标之间的基准间隙（逻辑像素，按所在显示器 DPI 缩放）。
const CARET_GAP: i32 = 4;

/// 光标上方短暂显示的中 / 英提示浮窗。
pub(super) struct CaretIndicator {
    hwnd: HWND,

    /// GDI 回退画法用的主题；按 DPI 与深浅重建。
    theme: RefCell<Rc<Theme>>,

    dpi: Cell<u32>,

    dark: Cell<bool>,

    /// 青简渲染器；`None` 走 GDI 回退。
    painter: SharedPainter,
}

impl CaretIndicator {
    pub(super) fn new(painter: SharedPainter) -> Result<Self> {
        CLASS.ensure(|| WNDCLASSEXW {
            lpfnWndProc: Some(wndproc),
            hInstance: super::module_handle(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        })?;
        let dpi = unsafe { GetDpiForSystem() }.max(96);
        let dark = resolve_dark(Appearance::default());
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST
                    | WS_EX_NOACTIVATE
                    | WS_EX_TRANSPARENT,
                CLASS_NAME,
                w!("青简状态提示"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(super::module_handle()),
                None,
            )?
        };
        Ok(Self {
            hwnd,
            theme: RefCell::new(Rc::new(Theme::new(dpi, dark))),
            dpi: Cell::new(dpi),
            dark: Cell::new(dark),
            painter,
        })
    }

    /// 在光标上方（靠顶翻下方）贴上模式徽标并重置 900 ms 自动收起定时器；前台全屏时直接收起。
    pub(super) fn show(&self, view: CaretIndicatorView) {
        if fullscreen::foreground_is_fullscreen() {
            self.hide();
            return;
        }
        let anchor = RECT {
            left: view.rect.left,
            top: view.rect.top,
            right: view.rect.right,
            bottom: view.rect.bottom,
        };
        self.sync_theme(anchor, view.appearance);
        let dpi = self.dpi.get();
        let dark = self.dark.get();
        let gap = ((CARET_GAP * dpi as i32) / 96).max(2);
        let work = monitor::work_area_near(POINT {
            x: anchor.left,
            y: anchor.top,
        });

        let rendered = {
            let mut painter = self.painter.borrow_mut();
            painter
                .as_mut()
                .and_then(|p| p.render_caret_indicator(&view.text, &view.locale, dark, dpi))
        };
        let updated = match rendered {
            Some(rendered) => {
                let content = (
                    rendered.content_width as i32,
                    rendered.content_height as i32,
                );
                if content.0 <= 0 || content.1 <= 0 {
                    self.hide();
                    return;
                }
                let overhang = rendered.visible_overhang();
                let overhang = (overhang.0 as i32, overhang.1 as i32);
                let (content_x, content_y) = place_above(anchor, content, overhang, work, gap);
                let position = (
                    content_x - rendered.content_x as i32,
                    content_y - rendered.content_y as i32,
                );
                layered::present(self.hwnd, &rendered.pixmap, position)
            }
            None => self.render_gdi(&view.text, anchor, work, gap),
        };

        if updated.is_ok() {
            let _ = unsafe {
                SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                )
            };
            unsafe { SetTimer(Some(self.hwnd), AUTO_HIDE_TIMER_ID, AUTO_HIDE_MS, None) };
        } else {
            self.hide();
        }
    }

    pub(super) fn hide(&self) {
        let _ = unsafe { KillTimer(Some(self.hwnd), AUTO_HIDE_TIMER_ID) };
        let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
    }

    fn sync_theme(&self, anchor: RECT, appearance: Appearance) {
        let monitor_dpi = monitor::dpi_near(POINT {
            x: anchor.left,
            y: anchor.top,
        });
        let dpi = match (monitor_dpi, unsafe { GetDpiForWindow(self.hwnd) }) {
            (Some(dpi), _) => dpi,
            (None, 0) => self.dpi.get(),
            (None, dpi) => dpi,
        };
        let dark = resolve_dark(appearance);
        if dpi != self.dpi.get() || dark != self.dark.get() {
            *self.theme.borrow_mut() = Rc::new(Theme::new(dpi, dark));
            self.dpi.set(dpi);
            self.dark.set(dark);
        }
    }

    /// 系统绘制回退（`renderer = "system"`）：复用候选窗 GDI 主题与分层阴影画紧凑圆角单字卡片。
    fn render_gdi(&self, text: &str, anchor: RECT, work: RECT, gap: i32) -> Result<()> {
        let theme = self.theme.borrow().clone();
        let margin = layered::shadow_margin(self.dpi.get());
        let hdc = unsafe { GetDC(Some(self.hwnd)) };
        let size = view::measure(hdc, theme.text_font, text);
        unsafe { ReleaseDC(Some(self.hwnd), hdc) };
        let height = size.cy + theme.padding;
        let width = (size.cx + theme.padding * 2).max(height);
        if width <= 0 || height <= 0 {
            return Err(Error::from(E_INVALIDARG));
        }
        let content = (width, height);
        let (content_x, content_y) = place_above(anchor, content, (0, 0), work, gap);
        let win_size = (content.0 + margin * 2, content.1 + margin * 2);
        let text = text.to_owned();
        layered::composite(
            self.hwnd,
            &Layered {
                content,
                margin,
                win_pos: (content_x - margin, content_y - margin),
                win_size,
                background: theme.background,
                corner_radius: theme.corner_radius,
                paint: &|hdc, client| {
                    unsafe { SetBkMode(hdc, TRANSPARENT) };
                    let ox = (client.right - size.cx) / 2;
                    let oy = (client.bottom - size.cy) / 2;
                    view::draw_text(hdc, theme.text_font, theme.cloud_color, ox, oy, &text);
                },
            },
        )
    }
}

impl Drop for CaretIndicator {
    fn drop(&mut self) {
        let _ = unsafe { KillTimer(Some(self.hwnd), AUTO_HIDE_TIMER_ID) };
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

/// 徽标内容左上角：优先贴光标正上方（让开底部投影 `overhang.1`），上方放不下时翻到光标下方
/// （让开顶部投影 `overhang.0`），水平与兜底均夹在所在显示器工作区 `work` 内。
fn place_above(
    anchor: RECT,
    content: (i32, i32),
    overhang: (i32, i32),
    work: RECT,
    gap: i32,
) -> (i32, i32) {
    let x = anchor
        .left
        .clamp(work.left, (work.right - content.0).max(work.left));
    let above = anchor.top - gap - overhang.1.max(0) - content.1;
    let below = anchor.bottom + gap + overhang.0.max(0);
    let max_y = (work.bottom - content.1).max(work.top);
    let y = if above >= work.top && above <= max_y {
        above
    } else if below >= work.top && below + content.1 <= work.bottom {
        below
    } else {
        above.clamp(work.top, max_y)
    };
    (x, y)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_TIMER if wparam.0 == AUTO_HIDE_TIMER_ID => {
            let _ = unsafe { KillTimer(Some(hwnd), AUTO_HIDE_TIMER_ID) };
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::place_above;
    use windows::Win32::Foundation::RECT;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn places_badge_above_caret_by_default() {
        let work = rect(0, 0, 1920, 1040);
        let anchor = rect(400, 300, 402, 322);
        let pos = place_above(anchor, (36, 36), (4, 10), work, 4);
        assert_eq!(pos, (400, 300 - 4 - 10 - 36));
    }

    #[test]
    fn flips_below_caret_when_near_top_edge() {
        let work = rect(0, 0, 1920, 1040);
        let anchor = rect(400, 20, 402, 42);
        let pos = place_above(anchor, (36, 36), (4, 10), work, 4);
        assert_eq!(pos, (400, 42 + 4 + 4));
    }

    #[test]
    fn clamps_horizontally_and_handles_negative_secondary_monitor() {
        let work = rect(-1920, -1080, 0, -40);
        let anchor = rect(-10, -1070, -8, -1048);
        let pos = place_above(anchor, (36, 36), (4, 10), work, 4);
        // 靠副屏右边界水平夹进工作区，靠副屏顶边自动翻到光标下方
        assert_eq!(pos, (-36, -1048 + 4 + 4));
    }
}
