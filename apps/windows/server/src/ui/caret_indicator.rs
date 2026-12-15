//! 中 / 英模式切换的短暂提示浮窗：点击穿透、不抢焦点、置顶的分层浮窗。
//! 支持两种摆放方式：
//! - 屏幕居中（缺省）：macOS 风格 88×88 毛玻璃大圆角卡片 + 底部主题色胶囊条，全软件通用，停留后平滑淡出；
//! - 光标上方：贴光标正上方（靠顶边翻下方）的紧凑主题色徽标。
//!
//! 缺省走青简渲染器适配当前主题与深浅色，`renderer = "system"` 时回退 GDI。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use qingjian_render::Pixmap;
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
use super::painter::{self, SharedPainter};
use super::status::fullscreen;
use super::window_class::WindowClass;
use crate::dispatch::{CaretIndicatorView, IndicatorPlacement};

const CLASS_NAME: PCWSTR = w!("QingjianCaretIndicator");
static CLASS: WindowClass = WindowClass::new();

/// 停留与淡出定时器编号与时长（毫秒）。
const HOLD_TIMER_ID: usize = 1;
const FADE_TIMER_ID: usize = 2;
const HOLD_MS: u32 = 650;
const STATIC_HOLD_MS: u32 = 850;
const FADE_TICK_MS: u32 = 16;
const FADE_DURATION_SECS: f32 = 0.22;

/// 徽标与光标之间的基准间隙（逻辑像素，按所在显示器 DPI 缩放）。
const CARET_GAP: i32 = 4;

/// 居中模式在 GDI 回退画法下的基准边长与圆角（逻辑像素）。
const GDI_HUD_SIDE: i32 = 88;
const GDI_HUD_RADIUS: i32 = 22;

struct FadeFrame {
    pixmap: Pixmap,
    position: (i32, i32),
    started: Option<Instant>,
}

thread_local! {
    /// 当前正在停留或平滑淡出的分层位图（按 `HWND` 键存），淡出结束或隐藏时立刻释放。
    static FADES: RefCell<HashMap<isize, FadeFrame>> = RefCell::new(HashMap::new());
}

/// 短暂显示的中 / 英模式提示浮窗（支持屏幕居中 HUD 与光标上方徽标）。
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

    /// 显示模式提示浮窗并重置自动收起 / 淡出定时器；前台全屏时直接收起。
    pub(super) fn show(&self, view: CaretIndicatorView) {
        if fullscreen::foreground_is_fullscreen() {
            self.hide();
            return;
        }
        stop_fade(self.hwnd);

        let (work, monitor_dpi, anchor) = match view.placement {
            IndicatorPlacement::Center => {
                let (work, dpi) = monitor::foreground_work_area_and_dpi();
                (work, dpi, None)
            }
            IndicatorPlacement::Caret(rect) => {
                let anchor = RECT {
                    left: rect.left,
                    top: rect.top,
                    right: rect.right,
                    bottom: rect.bottom,
                };
                let point = POINT {
                    x: anchor.left,
                    y: anchor.top,
                };
                (
                    monitor::work_area_near(point),
                    monitor::dpi_near(point),
                    Some(anchor),
                )
            }
        };
        self.sync_theme(monitor_dpi, view.appearance);
        let dpi = self.dpi.get();
        let dark = self.dark.get();
        let gap = ((CARET_GAP * dpi as i32) / 96).max(2);

        let rendered = {
            let mut painter = self.painter.borrow_mut();
            painter.as_mut().and_then(|p| match view.placement {
                IndicatorPlacement::Center => {
                    p.render_center_mode_hud(&view.text, &view.locale, dark, dpi)
                }
                IndicatorPlacement::Caret(_) => {
                    p.render_caret_indicator(&view.text, &view.locale, dark, dpi)
                }
            })
        };
        let mut fade_frame = None;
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
                let (content_x, content_y) = match anchor {
                    Some(anchor) => {
                        let overhang = rendered.visible_overhang();
                        let overhang = (overhang.0 as i32, overhang.1 as i32);
                        place_above(anchor, content, overhang, work, gap)
                    }
                    None => place_center(content, work),
                };
                let position = (
                    content_x - rendered.content_x as i32,
                    content_y - rendered.content_y as i32,
                );
                let result = layered::present(self.hwnd, &rendered.pixmap, position);
                if result.is_ok() && view.animations && !painter::reduce_motion() {
                    fade_frame = Some(FadeFrame {
                        pixmap: rendered.pixmap,
                        position,
                        started: None,
                    });
                }
                result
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
            let hold_ms = if let Some(frame) = fade_frame {
                let key = self.hwnd.0 as isize;
                FADES.with(|fades| {
                    if let Ok(mut map) = fades.try_borrow_mut() {
                        map.insert(key, frame);
                    }
                });
                HOLD_MS
            } else {
                STATIC_HOLD_MS
            };
            unsafe { SetTimer(Some(self.hwnd), HOLD_TIMER_ID, hold_ms, None) };
        } else {
            self.hide();
        }
    }

    pub(super) fn hide(&self) {
        stop_fade(self.hwnd);
        let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
    }

    fn sync_theme(&self, monitor_dpi: Option<u32>, appearance: Appearance) {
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

    /// 系统绘制回退（`renderer = "system"`）：复用候选窗 GDI 主题与分层阴影画圆角单字卡片。
    fn render_gdi(&self, text: &str, anchor: Option<RECT>, work: RECT, gap: i32) -> Result<()> {
        let theme = self.theme.borrow().clone();
        let dpi = self.dpi.get();
        let margin = layered::shadow_margin(dpi);
        let hdc = unsafe { GetDC(Some(self.hwnd)) };
        let size = view::measure(hdc, theme.text_font, text);
        unsafe { ReleaseDC(Some(self.hwnd), hdc) };
        let (content, (content_x, content_y), corner_radius) = match anchor {
            Some(anchor) => {
                let height = size.cy + theme.padding;
                let width = (size.cx + theme.padding * 2).max(height);
                if width <= 0 || height <= 0 {
                    return Err(Error::from(E_INVALIDARG));
                }
                let content = (width, height);
                let pos = place_above(anchor, content, (0, 0), work, gap);
                (content, pos, theme.corner_radius)
            }
            None => {
                let side = ((GDI_HUD_SIDE * dpi as i32) / 96).max(48);
                let radius = ((GDI_HUD_RADIUS * dpi as i32) / 96).max(theme.corner_radius);
                let content = (side, side);
                let pos = place_center(content, work);
                (content, pos, radius)
            }
        };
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
                corner_radius,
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
        stop_fade(self.hwnd);
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

fn stop_fade(hwnd: HWND) {
    let _ = unsafe { KillTimer(Some(hwnd), HOLD_TIMER_ID) };
    let _ = unsafe { KillTimer(Some(hwnd), FADE_TIMER_ID) };
    let key = hwnd.0 as isize;
    FADES.with(|fades| {
        if let Ok(mut map) = fades.try_borrow_mut() {
            map.remove(&key);
        }
    });
}

/// 平滑淡出不透明度（smoothstep：`0.0 → 255`，`1.0 → 0`），起步与收尾均无突变。
fn fade_alpha(progress: f32) -> u8 {
    let t = progress.clamp(0.0, 1.0);
    let opacity = 1.0 - t * t * (3.0 - 2.0 * t);
    (opacity * 255.0).round().clamp(0.0, 255.0) as u8
}

/// 居中浮窗内容左上角：精确落于活动显示器工作区正中，窗口比工作区还大时夹在工作区内。
fn place_center(content: (i32, i32), work: RECT) -> (i32, i32) {
    let work_w = (work.right - work.left).max(0);
    let work_h = (work.bottom - work.top).max(0);
    let x = work.left + (work_w - content.0) / 2;
    let y = work.top + (work_h - content.1) / 2;
    (
        x.clamp(work.left, (work.right - content.0).max(work.left)),
        y.clamp(work.top, (work.bottom - content.1).max(work.top)),
    )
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
        WM_TIMER if wparam.0 == HOLD_TIMER_ID => {
            let _ = unsafe { KillTimer(Some(hwnd), HOLD_TIMER_ID) };
            let key = hwnd.0 as isize;
            let start_fade = FADES.with(|fades| {
                if let Ok(mut map) = fades.try_borrow_mut()
                    && let Some(frame) = map.get_mut(&key)
                {
                    frame.started = Some(Instant::now());
                    return true;
                }
                false
            });
            if start_fade {
                unsafe { SetTimer(Some(hwnd), FADE_TIMER_ID, FADE_TICK_MS, None) };
            } else {
                let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == FADE_TIMER_ID => {
            let key = hwnd.0 as isize;
            let finished = FADES.with(|fades| {
                let Ok(map) = fades.try_borrow() else {
                    return true;
                };
                let Some(frame) = map.get(&key) else {
                    return true;
                };
                let elapsed = frame
                    .started
                    .map_or(FADE_DURATION_SECS, |started| started.elapsed().as_secs_f32());
                let alpha = fade_alpha(elapsed / FADE_DURATION_SECS);
                if alpha == 0 {
                    return true;
                }
                layered::present_with_alpha(hwnd, &frame.pixmap, frame.position, alpha).is_err()
            });
            if finished {
                stop_fade(hwnd);
                let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::{fade_alpha, place_above, place_center};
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

    #[test]
    fn places_center_hud_dead_center_on_primary_and_secondary_monitors() {
        let primary = rect(0, 0, 2560, 1392);
        assert_eq!(place_center((110, 110), primary), (1225, 641));

        let secondary = rect(-1920, -1080, 0, -40);
        assert_eq!(place_center((110, 110), secondary), (-1015, -615));

        let tiny = rect(10, 20, 50, 60);
        assert_eq!(place_center((110, 110), tiny), (10, 20));
    }

    #[test]
    fn fade_alpha_decreases_smoothly_to_zero() {
        assert_eq!(fade_alpha(0.0), 255);
        assert_eq!(fade_alpha(0.5), 128);
        assert_eq!(fade_alpha(1.0), 0);
        assert_eq!(fade_alpha(1.5), 0);
        assert!(fade_alpha(0.25) > fade_alpha(0.5));
        assert!(fade_alpha(0.5) > fade_alpha(0.75));
    }
}
