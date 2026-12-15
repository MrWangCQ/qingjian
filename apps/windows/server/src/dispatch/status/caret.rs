use qingjian_platform::Appearance;
use qingjian_platform::protocol::ScreenRect;

/// 模式提示浮窗的摆放方式：屏幕居中（macOS 风格毛玻璃方块）或贴近光标上方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndicatorPlacement {
    /// 活动显示器工作区正中（全软件通用，不依赖应用上报光标坐标）。
    Center,

    /// 输入光标上方（物理像素矩形）。
    Caret(ScreenRect),
}

/// 中 / 英状态提示一次要显示的内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaretIndicatorView {
    /// 显示的短文字（「中」「英」「越」）。
    pub text: String,

    /// 汉字地区字形（`zh-CN` / `zh-TW` 等），给渲染器选字体。
    pub locale: String,

    /// 外观：跟随系统 / 浅色 / 深色。
    pub appearance: Appearance,

    /// 是否启用淡出过渡动画（跟随 `[general] animations`）。
    pub animations: bool,

    /// 浮窗摆放方式与锚点。
    pub placement: IndicatorPlacement,
}
