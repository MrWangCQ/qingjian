use serde::{Deserialize, Serialize};

/// 模式提示浮窗的位置（Windows）：屏幕居中（macOS 风格毛玻璃方块）或光标上方紧凑徽标。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeIndicatorPosition {
    /// 活动窗口所在显示器工作区正中：全软件通用，不依赖应用上报光标坐标。
    #[default]
    Center,

    /// 输入光标上方紧凑徽标：切入输入框与切换中英时跟随光标。
    Caret,
}

impl ModeIndicatorPosition {
    /// 全部取值，设置界面按这个顺序列出。
    pub const ALL: [Self; 2] = [Self::Center, Self::Caret];

    /// 配置文件里的写法。
    pub fn key(self) -> &'static str {
        match self {
            Self::Center => "center",
            Self::Caret => "caret",
        }
    }

    /// 旧版 Windows 设置界面用的中文标签（新版设置走多语言目录）。
    pub fn zh_label(self) -> &'static str {
        match self {
            Self::Center => "屏幕居中",
            Self::Caret => "光标上方",
        }
    }
}

/// `[status_bar]` 分节：桌面上常驻、可拖动的悬浮状态条（显示当前中 / 英，可选双拼方案）。
/// 与任务栏的中 / 英指示器（语言栏按钮）并存，各是一条。位置记在这里，重启后回到原处。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StatusBarConfig {
    /// 是否显示悬浮状态条。缺省关。
    pub enabled: bool,

    /// 记住的屏幕横坐标（内容左上角物理像素）；没拖动过为 `None`，首次按屏幕右下角摆放。
    pub x: Option<i32>,

    /// 记住的屏幕纵坐标（内容左上角物理像素）。
    pub y: Option<i32>,

    /// 大小（百分比，60–150），见 [`Self::size`]。与候选字号无关。
    pub size: u8,

    /// 切换中英时短暂显示当前中 / 英状态提示（屏幕居中 HUD 或光标上方徽标）。缺省开。
    #[serde(default = "default_caret_indicator")]
    pub caret_indicator: bool,

    /// 状态提示显示位置：`center` 屏幕居中（缺省）/ `caret` 光标上方。
    #[serde(default)]
    pub indicator_position: ModeIndicatorPosition,
}

fn default_caret_indicator() -> bool {
    true
}

impl Default for StatusBarConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            x: None,
            y: None,
            size: 100,
            caret_indicator: true,
            indicator_position: ModeIndicatorPosition::Center,
        }
    }
}

impl StatusBarConfig {
    /// 缩放倍数，写出范围的收到 60%–150%。
    pub fn size(&self) -> f32 {
        f32::from(self.size.clamp(60, 150)) / 100.0
    }
}

#[cfg(test)]
mod tests {
    use super::{ModeIndicatorPosition, StatusBarConfig};

    #[test]
    fn caret_indicator_defaults_on_and_loads_from_legacy_toml() {
        let defaults = StatusBarConfig::default();
        assert!(defaults.caret_indicator);
        assert_eq!(defaults.indicator_position, ModeIndicatorPosition::Center);

        let legacy: StatusBarConfig = toml::from_str("enabled = false\nsize = 100\n").unwrap();
        assert!(legacy.caret_indicator);
        assert_eq!(legacy.indicator_position, ModeIndicatorPosition::Center);

        let disabled: StatusBarConfig = toml::from_str("caret_indicator = false\n").unwrap();
        assert!(!disabled.caret_indicator);

        let caret: StatusBarConfig = toml::from_str("indicator_position = \"caret\"\n").unwrap();
        assert_eq!(caret.indicator_position, ModeIndicatorPosition::Caret);
        assert_eq!(caret.indicator_position.key(), "caret");

        let center: StatusBarConfig = toml::from_str("indicator_position = \"center\"\n").unwrap();
        assert_eq!(center.indicator_position, ModeIndicatorPosition::Center);
        assert_eq!(center.indicator_position.key(), "center");
    }
}
