use qingjian_platform::Appearance;
use qingjian_platform::protocol::ScreenRect;

/// 光标上方中 / 英状态提示一次要显示的内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaretIndicatorView {
    /// 显示的短文字（「中」「英」「越」）。
    pub text: String,

    /// 汉字地区字形（`zh-CN` / `zh-TW` 等），给渲染器选字体。
    pub locale: String,

    /// 外观：跟随系统 / 浅色 / 深色。
    pub appearance: Appearance,

    /// 光标在屏幕上的物理像素矩形。
    pub rect: ScreenRect,
}
