//! 光标上方的紧凑中 / 英状态提示徽标（Windows）：切换中英或切进输入框时短暂弹出。
//!
//! 不走 `status.root` 节点树，避免把波奇酱 / 初音等主题里带人物立绘的大状态条直接搬到光标上方；
//! 底色、圆角、阴影取主题 `status`，强调字色在自定义 `status.root` 的主题里改取 `keyboard.initial`（`@fresh`），
//! 边框取 `menu.line`（缺省 `panel.divider`），确保全部内置与自定义主题在浅 / 深色下都协调清晰。

use bamboo_slip::taffy::{
    AlignItems, Dimension, Display, FlexDirection, JustifyContent, LengthPercentageAuto, Rect, Size,
    Style,
};
use bamboo_slip::{
    BoxPaint, Color, Effect, EffectKind, Fill, FontSpec, FontWeight, RenderError, Scene, TextStyle,
    Visual,
};

use super::{Rendered, Renderer};
use crate::theme::file::ColorSpec;
use crate::theme::file::node::EffectSpec;
use crate::theme::{TextSizes, Theme};

/// 徽标字号与行高（点），保持紧凑，不随用户候选字号放大。
const FONT_SIZE: f32 = 13.0;
const LINE_HEIGHT: f32 = 18.0;

/// 徽标文字四周内边距与细边框宽度（点）。
const PADDING_X: f32 = 7.0;
const PADDING_Y: f32 = 3.0;
const BORDER_WIDTH: f32 = 0.75;

/// 徽标文字最小字重（semibold），单字在浅 / 深背景上都利落可辨。
const MIN_WEIGHT: u16 = 600;

/// 屏幕居中 macOS 风格毛玻璃提示方块尺寸与排版（点）。
const HUD_SIZE: f32 = 88.0;
const HUD_RADIUS: f32 = 22.0;
const HUD_FONT_SIZE: f32 = 36.0;
const HUD_LINE_HEIGHT: f32 = 40.0;
const HUD_BAR_WIDTH: f32 = 20.0;
const HUD_BAR_HEIGHT: f32 = 3.0;
const HUD_BAR_GAP: f32 = 8.0;
const HUD_BORDER_WIDTH: f32 = 1.0;

impl Renderer {
    /// 画光标上方短暂显示的模式徽标（如「中」「英」「越」）。
    pub fn render_caret_indicator(
        &mut self,
        text: &str,
        locale: &str,
        theme: &Theme,
        scale: f32,
    ) -> Result<Rendered, RenderError> {
        let theme = &theme.with_text_sizes(TextSizes::default());
        self.follow_locale(locale);
        self.stage.text().use_families(theme.families());

        let spec = &theme.file().status;
        let base_font = theme.font_ref(&spec.font);
        let font = FontSpec {
            size: FONT_SIZE,
            line_height: LINE_HEIGHT,
            weight: FontWeight(base_font.weight.0.max(MIN_WEIGHT)),
            ..base_font
        };
        let foreground = badge_foreground(theme);
        let text_style = TextStyle::new(
            font.scaled(scale),
            font.size,
            foreground,
            theme.text_gamma(),
        );
        let measured = self.stage.text().measure(text, &text_style);
        let content_height = ((LINE_HEIGHT + PADDING_Y * 2.0) * scale).ceil();
        let content_width = (measured.width + PADDING_X * 2.0 * scale)
            .ceil()
            .max(content_height);

        let background = theme.color(&spec.background);
        let border_ref = theme
            .file()
            .menu
            .line
            .as_ref()
            .unwrap_or(&theme.file().panel.divider);
        let border_color = theme.color(border_ref);
        let border_width = (BORDER_WIDTH * scale).max(1.0);
        let radius = (spec.radius * scale).min(content_height / 2.0);

        let mut scene = Scene::new();
        let label = scene.node(
            Style::default(),
            Visual::Text {
                text: text.to_owned(),
                style: text_style,
            },
            &[],
        )?;
        let root = scene.node(
            Style {
                display: Display::Flex,
                justify_content: JustifyContent::CENTER,
                align_items: AlignItems::CENTER,
                size: Size {
                    width: Dimension::length(content_width),
                    height: Dimension::length(content_height),
                },
                ..Style::default()
            },
            Visual::Box(BoxPaint {
                fill: Some(Fill::Solid(background)),
                border: Some((border_width, border_color)),
                radius,
            }),
            &[label],
        )?;
        let effects: Vec<Effect> = spec
            .effects
            .iter()
            .map(|effect| badge_effect(effect, theme, scale))
            .collect();
        scene.set_effects(root, effects);
        scene.layout(root, self.stage.text())?;

        Ok(Rendered::new(
            self.stage
                .rasterize(&scene, root, (content_width, content_height), scale)?,
            Vec::new(),
        ))
    }

    /// 画屏幕居中 macOS 风格毛玻璃模式提示方块（风格 A：`88×88 pt` 大圆角卡片 + 主字 + 主题色胶囊条）。
    ///
    /// 底面采用纵向半透明毛玻璃渐变、1px 边缘高光描边、顶部柔和内高光与双层悬浮投影；
    /// 底部胶囊条自动同步当前青简主题的强调色（深色模式下带柔和主题辉光）。
    pub fn render_center_mode_hud(
        &mut self,
        text: &str,
        locale: &str,
        theme: &Theme,
        scale: f32,
    ) -> Result<Rendered, RenderError> {
        let theme = &theme.with_text_sizes(TextSizes::default());
        self.follow_locale(locale);
        self.stage.text().use_families(theme.families());

        let side = (HUD_SIZE * scale).round();
        let radius = HUD_RADIUS * scale;
        let border_width = (HUD_BORDER_WIDTH * scale).max(1.0);
        let dark = theme.is_dark();
        let palette = center_hud_palette(dark, scale);
        let accent = badge_foreground(theme);

        let base_font = theme.font_ref(&theme.file().status.font);
        let font = FontSpec {
            size: HUD_FONT_SIZE,
            line_height: HUD_LINE_HEIGHT,
            weight: FontWeight(base_font.weight.0.max(MIN_WEIGHT)),
            ..base_font
        };
        let text_style = TextStyle::new(
            font.scaled(scale),
            font.size,
            palette.ink,
            theme.text_gamma(),
        );

        let mut scene = Scene::new();
        let label = scene.node(
            Style::default(),
            Visual::Text {
                text: text.to_owned(),
                style: text_style,
            },
            &[],
        )?;
        let bar_height = (HUD_BAR_HEIGHT * scale).max(2.0);
        let bar = scene.node(
            Style {
                size: Size {
                    width: Dimension::length((HUD_BAR_WIDTH * scale).round()),
                    height: Dimension::length(bar_height),
                },
                margin: Rect {
                    top: LengthPercentageAuto::length(HUD_BAR_GAP * scale),
                    right: LengthPercentageAuto::length(0.0),
                    bottom: LengthPercentageAuto::length(0.0),
                    left: LengthPercentageAuto::length(0.0),
                },
                ..Style::default()
            },
            Visual::solid(accent, bar_height / 2.0),
            &[],
        )?;
        if dark {
            scene.set_effects(
                bar,
                vec![Effect {
                    kind: EffectKind::DropShadow,
                    x: 0.0,
                    y: 0.0,
                    blur: 8.0 * scale,
                    spread: 0.0,
                    color: Color::rgba(accent.r, accent.g, accent.b, 85),
                }],
            );
        }

        let root = scene.node(
            Style {
                display: Display::Flex,
                flex_direction: FlexDirection::Column,
                justify_content: JustifyContent::CENTER,
                align_items: AlignItems::CENTER,
                size: Size {
                    width: Dimension::length(side),
                    height: Dimension::length(side),
                },
                ..Style::default()
            },
            Visual::Box(BoxPaint {
                fill: Some(Fill::Linear {
                    angle: 180.0,
                    stops: vec![(palette.top, 0.0), (palette.bottom, 1.0)],
                }),
                border: Some((border_width, palette.border)),
                radius,
            }),
            &[label, bar],
        )?;
        scene.set_effects(root, palette.effects);
        scene.layout(root, self.stage.text())?;

        Ok(Rendered::new(
            self.stage.rasterize(&scene, root, (side, side), scale)?,
            Vec::new(),
        ))
    }
}

struct CenterHudPalette {
    top: Color,
    bottom: Color,
    border: Color,
    ink: Color,
    effects: Vec<Effect>,
}

/// 风格 A 毛玻璃卡片的浅 / 深色调色板与光影层次。
fn center_hud_palette(dark: bool, scale: f32) -> CenterHudPalette {
    if dark {
        CenterHudPalette {
            top: Color::rgba(46, 46, 52, 224),
            bottom: Color::rgba(28, 28, 32, 214),
            border: Color::rgba(255, 255, 255, 41),
            ink: Color::rgb(0xF5, 0xF5, 0xF7),
            effects: vec![
                Effect {
                    kind: EffectKind::DropShadow,
                    x: 0.0,
                    y: 14.0 * scale,
                    blur: 28.0 * scale,
                    spread: 0.0,
                    color: Color::rgba(0, 0, 0, 112),
                },
                Effect {
                    kind: EffectKind::DropShadow,
                    x: 0.0,
                    y: 2.0 * scale,
                    blur: 6.0 * scale,
                    spread: 0.0,
                    color: Color::rgba(0, 0, 0, 72),
                },
                Effect {
                    kind: EffectKind::InnerShadow,
                    x: 0.0,
                    y: 1.5 * scale,
                    blur: 1.0 * scale,
                    spread: 0.0,
                    color: Color::rgba(255, 255, 255, 40),
                },
            ],
        }
    } else {
        CenterHudPalette {
            top: Color::rgba(255, 255, 255, 235),
            bottom: Color::rgba(242, 243, 247, 219),
            border: Color::rgba(0, 0, 0, 23),
            ink: Color::rgb(0x1D, 0x1D, 0x1F),
            effects: vec![
                Effect {
                    kind: EffectKind::DropShadow,
                    x: 0.0,
                    y: 14.0 * scale,
                    blur: 28.0 * scale,
                    spread: 0.0,
                    color: Color::rgba(15, 23, 42, 36),
                },
                Effect {
                    kind: EffectKind::DropShadow,
                    x: 0.0,
                    y: 2.0 * scale,
                    blur: 6.0 * scale,
                    spread: 0.0,
                    color: Color::rgba(15, 23, 42, 20),
                },
                Effect {
                    kind: EffectKind::InnerShadow,
                    x: 0.0,
                    y: 1.5 * scale,
                    blur: 1.0 * scale,
                    spread: 0.0,
                    color: Color::rgba(255, 255, 255, 217),
                },
            ],
        }
    }
}

/// 徽标文字色：常规主题取 `status.emphasized`（`@status_accent`），自定义 `status.root` 的立绘主题
/// 优先取 `@fresh`（缺省回退 `keyboard.initial`），避免误继承基类青简青色或低对比度浅粉。
fn badge_foreground(theme: &Theme) -> Color {
    let spec = &theme.file().status;
    if spec.root.is_some() {
        theme
            .variable("fresh")
            .unwrap_or_else(|| theme.color(&theme.file().keyboard.initial))
    } else {
        theme.color(&spec.emphasized)
    }
}

fn badge_effect(spec: &EffectSpec, theme: &Theme, scale: f32) -> Effect {
    let color = match &spec.shadow().color {
        ColorSpec::Fixed(color)
        | ColorSpec::Switch {
            otherwise: color, ..
        } => color,
    };
    spec.to_effect(scale, theme.color(color))
}

#[cfg(test)]
mod tests {
    use bamboo_slip::{Color, FontLibrary};

    use super::badge_foreground;
    use crate::renderer::Renderer;
    use crate::theme::ThemeLibrary;

    #[test]
    fn tree_themes_pick_their_own_accent_instead_of_base_cyan() {
        let themes = ThemeLibrary::load(None);
        let qingjian = themes.resolve("qingjian", false);
        let base = badge_foreground(&qingjian);
        for id in ["bocchi", "miku", "sakura", "dafeiyu"] {
            let theme = themes.resolve(id, false);
            assert_ne!(badge_foreground(&theme), base, "{id}");
        }
        let miku = themes.resolve("miku", false);
        assert_eq!(badge_foreground(&miku), Color::rgba(0x1f, 0xa8, 0xb8, 0xff));
    }

    #[test]
    fn renders_compact_badge_for_standard_and_tree_themes() {
        // 没有系统字体的环境（CI 容器）跳过栅格验证
        let Ok(library) = FontLibrary::system("zh-CN") else {
            return;
        };
        let themes = ThemeLibrary::load(None);
        let mut renderer = Renderer::new(library);
        for id in ["qingjian", "slate", "bocchi", "miku"] {
            let theme = themes.resolve(id, false);
            let out = renderer
                .render_caret_indicator("中", "zh-CN", &theme, 2.0)
                .unwrap_or_else(|error| panic!("{id} 徽标渲染失败：{error}"));
            assert!(out.content_width > 0 && out.content_height > 0, "{id}");
            // 单字徽标应紧凑见方，不能把立绘主题 70 pt 的人物装饰宽度带进来
            assert!(
                out.content_width <= 80 && out.content_height <= 80,
                "{id}: {}x{}",
                out.content_width,
                out.content_height
            );
            assert!(out.pixmap.width() >= out.content_width, "{id}");
            assert!(out.pixmap.height() >= out.content_height, "{id}");
        }
    }

    #[test]
    fn renders_center_mode_hud_square_for_light_and_dark_themes() {
        // 没有系统字体的环境（CI 容器）跳过栅格验证
        let Ok(library) = FontLibrary::system("zh-CN") else {
            return;
        };
        let themes = ThemeLibrary::load(None);
        let mut renderer = Renderer::new(library);
        for dark in [false, true] {
            for id in ["qingjian", "slate", "bocchi", "miku"] {
                let theme = themes.resolve(id, dark);
                let out = renderer
                    .render_center_mode_hud("中", "zh-CN", &theme, 2.0)
                    .unwrap_or_else(|error| panic!("{id} (dark={dark}) 居中 HUD 渲染失败：{error}"));
                assert_eq!(out.content_width, 176, "{id} dark={dark}");
                assert_eq!(out.content_height, 176, "{id} dark={dark}");
                assert!(out.pixmap.width() > out.content_width, "{id} dark={dark}");
                assert!(out.pixmap.height() > out.content_height, "{id} dark={dark}");
            }
        }
    }
}
