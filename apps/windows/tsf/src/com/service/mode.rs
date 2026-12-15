//! 中 / 英模式：全局一份，存在 Server 那边，所有应用共用。
//! 用户在这里切了就报给 Server（[`TextService_Impl::set_english_mode`]）；激活、得到焦点和每隔几拍的轮询
//! 向 Server 取当前模式跟上（[`TextService_Impl::sync_mode_from_server`]）。切模式先把组着的内容落定；
//! 指示器走语言栏按钮 + 转换模式 compartment；用户点任务栏中 / 英走按钮的点击，转换模式被别人改了由
//! compartment 回调反向同步（只认前台线程）。
//! 切换键与内置英文模式开关由 Server 经协议下发（[`TextService_Impl::apply_input_settings`]），DLL 不读配置文件。

use std::time::{Duration, Instant};

use windows::Win32::UI::TextServices::{ITfContext, ITfKeystrokeMgr, ITfLangBarItemMgr};
use windows::core::Interface;

use qingjian_platform::SwitchKeys;
use qingjian_platform::protocol::{InputSettings, ScreenRect};

use super::TextService_Impl;
use crate::com::key::preserved;
use crate::com::log::log;
use crate::com::mode::{self, ModeButton, sink};

/// 激活后、得到焦点后多久内忽略系统写回的转换模式：msctf 在 TIP 激活后约 200–300 ms 会把 profile 存的
/// 转换模式写回 compartment，应用刚拿到焦点时也可能写回；不忽略的话它会被当成用户操作、改掉全局模式。
pub(super) const CONVERSION_RESTORE_GUARD: std::time::Duration =
    std::time::Duration::from_millis(1200);

/// 同一上下文上聚焦类光标提示探测的去重窗口：合并切窗 / 激活瞬间连发的多个焦点回调。
const FOCUS_DEDUP_WINDOW: Duration = Duration::from_millis(250);

impl TextService_Impl {
    /// 应用中英模式的两项设置：激活时与配置变更时都走这里。
    ///
    /// 内置英文模式开关在运行中翻转时，语言栏的中 / 英按钮与转换模式回调跟着登记 / 撤掉（激活时由 `Activate`
    /// 自己按开关登记，这里只管激活之后的变化），设置窗口改完不用切走再切回输入法。
    pub(super) fn apply_mode_settings(&self, english_mode: bool, switch_keys: SwitchKeys) {
        let was_enabled = self.mode_state.enabled();
        let third = self
            .input_settings
            .get()
            .map_or(qingjian_platform::ThirdInputMethod::Off, |input| {
                input.double_shift_input
            });
        self.mode_state
            .set_settings(english_mode, switch_keys, third);
        // 关掉内置英文模式时立刻回中文，别停在一个再也切不回去的英文状态（Server 那份也跟着回中文）。
        if !english_mode && self.mode_state.english() {
            self.mode_state.set_english(false);
            self.refresh_mode_indicator();
        }
        if was_enabled != english_mode && self.is_active() {
            if english_mode {
                log("打开了内置英文模式：登记中 / 英按钮");
                self.add_lang_bar_item();
                self.advise_mode_sinks();
            } else {
                log("关掉了内置英文模式：撤掉中 / 英按钮");
                self.unadvise_mode_sinks();
                self.remove_lang_bar_item();
            }
        }
        self.sync_switch_preserved_key(switch_keys.ctrl_alt_space);
    }

    /// `Activate` 是否已经走完（[`super::ACTIVE`] 在它末尾才设）。
    fn is_active(&self) -> bool {
        super::ACTIVE.with(|active| active.try_borrow().is_ok_and(|slot| slot.is_some()))
    }

    /// 应用 Server 下发的按键行为设置：`OpenSession` 的回包给一次，之后每一拍 `SyncMode` 也都带着。
    /// 值没变就什么都不做，所以设置窗口改完在下一拍（约 320 ms）生效，不用切走再切回输入法。
    pub(super) fn apply_input_settings(&self, input: InputSettings) {
        // DLL 排查日志开关跟随 Server 的 `[general] log_level = "debug"`，缺省关闭不落盘。
        crate::com::log::set_enabled(input.tsf_log);
        // 候选窗画法（字号 / 字重 / 倒排）也只有 Server 知道；系统界面宿主里那扇窗按它重建字体。
        self.shared
            .set_candidate_style(crate::com::candidates::Style::from_settings(&input));
        // 若常驻保留键即将变化，先撤掉组句期动态保留键，避免改绑到同一纯 Ctrl+字母组合时冲突。
        let pronounce = input.pronounce.filter(|combo| combo.modifiers.option);
        let always_on_changing = self.punctuation_combo.get() != input.toggle_punctuation
            || self.traditional_combo.get() != input.toggle_traditional
            || self.predict_combo.get() != input.predict
            || self.pronounce_combo.get() != pronounce;
        if always_on_changing {
            let thread_mgr = self.thread_mgr.borrow().clone();
            if let Some(thread_mgr) = thread_mgr
                && let Ok(keystroke) = thread_mgr.cast::<ITfKeystrokeMgr>()
            {
                self.drop_composing_preserved_keys(&keystroke);
            }
        }
        // 获焦可能早于 Activate；与标点键一样，只有登记成功才记住组合，下一拍可补登记。
        self.sync_punctuation_key(input.toggle_punctuation);
        self.sync_traditional_key(input.toggle_traditional);
        if self.predict_combo.get() != input.predict {
            let thread_mgr = self.thread_mgr.borrow().clone();
            if let Some(thread_mgr) = thread_mgr
                && let Ok(keystroke) = thread_mgr.cast::<ITfKeystrokeMgr>()
            {
                if let Some(combo) = self.predict_combo.take() {
                    preserved::unregister(&keystroke, &preserved::GUID_PREDICT, combo);
                }
                if let Some(combo) = input.predict {
                    match preserved::register(
                        &keystroke,
                        self.client_id.get(),
                        &preserved::GUID_PREDICT,
                        combo,
                        "AI 联想（青简）",
                    ) {
                        Ok(()) => {
                            self.predict_combo.set(Some(combo));
                            log(&format!("AI 联想快捷键已登记为保留键: {combo}"));
                        }
                        Err(error) => log(&format!("登记 AI 联想快捷键失败: {error}")),
                    }
                }
            }
        }
        // 带 Alt 的组合不会进入普通击键 sink，必须登记成保留键；命中后仍只在组句时接管。
        if self.pronounce_combo.get() != pronounce {
            let thread_mgr = self.thread_mgr.borrow().clone();
            if let Some(thread_mgr) = thread_mgr
                && let Ok(keystroke) = thread_mgr.cast::<ITfKeystrokeMgr>()
            {
                if let Some(combo) = self.pronounce_combo.take() {
                    preserved::unregister(&keystroke, &preserved::GUID_PRONOUNCE, combo);
                }
                if let Some(combo) = pronounce {
                    match preserved::register(
                        &keystroke,
                        self.client_id.get(),
                        &preserved::GUID_PRONOUNCE,
                        combo,
                        "朗读当前候选（青简）",
                    ) {
                        Ok(()) => {
                            self.pronounce_combo.set(Some(combo));
                            log(&format!("pronounce preserved key registered: {combo}"));
                        }
                        Err(error) => {
                            log(&format!(
                                "pronounce preserved key registration failed: {error}"
                            ));
                        }
                    }
                }
            }
        }
        if self.input_settings.replace(Some(input)) == Some(input) {
            if always_on_changing {
                self.sync_composing_preserved_keys();
            }
            return;
        }
        log(&format!(
            "按键行为设置：中英切换键 {}，内置英文模式 {}，Shift 字母进组句 {}，英文候选 {}",
            input.switch_mode.describe(),
            input.english_mode,
            input.shift_letter_compose,
            input.english_candidates
        ));
        self.apply_mode_settings(input.english_mode, input.switch_mode);
        self.sync_composing_preserved_keys();
    }

    /// 简繁组合由 Server 下发，热加载后撤旧键、登记新键。
    fn sync_traditional_key(&self, combo: Option<qingjian_platform::KeyCombo>) {
        if self.traditional_combo.get() == combo {
            return;
        }
        let Some(thread_mgr) = self.thread_mgr.borrow().clone() else {
            return;
        };
        let Ok(keystroke) = thread_mgr.cast::<ITfKeystrokeMgr>() else {
            return;
        };
        if let Some(old) = self.traditional_combo.take() {
            preserved::unregister_traditional(&keystroke, old);
        }
        if let Some(combo) = combo {
            match preserved::register_traditional(&keystroke, self.client_id.get(), combo) {
                Ok(()) => {
                    self.traditional_combo.set(Some(combo));
                    log(&format!("简繁切换快捷键已登记为保留键: {combo}"));
                }
                Err(error) => log(&format!("登记简繁切换键失败: {error}")),
            }
        }
    }

    /// Ctrl + Alt + Space 是组合键、走 TSF 保留键（与「翻译选中文字」同一套）；没勾就撤掉登记，免得白占着。
    fn sync_switch_preserved_key(&self, want: bool) {
        if want == self.switch_preserved.get() {
            return;
        }
        let Some(thread_mgr) = self.thread_mgr.borrow().clone() else {
            return;
        };
        let Ok(keystroke) = thread_mgr.cast::<ITfKeystrokeMgr>() else {
            return;
        };
        if want {
            match preserved::register_switch_mode(&keystroke, self.client_id.get()) {
                Ok(()) => {
                    self.switch_preserved.set(true);
                    log("中英切换键 Ctrl + Alt + Space 已登记为保留键");
                }
                Err(error) => log(&format!("登记 Ctrl + Alt + Space 切换键失败: {error}")),
            }
        } else {
            preserved::unregister_switch_mode(&keystroke);
            self.switch_preserved.set(false);
        }
    }

    /// 停用时撤掉 Ctrl + Alt + Space 的保留键登记。
    pub(super) fn drop_switch_preserved_key(&self, keystroke: &ITfKeystrokeMgr) {
        if self.switch_preserved.replace(false) {
            preserved::unregister_switch_mode(keystroke);
        }
    }

    /// 用户在这个应用里切了模式（切换键、语言栏按钮、右键菜单）：改状态、刷指示器，报给 Server 成为全局模式。
    pub(super) fn set_english_mode(&self, english: bool) {
        if self.switch_mode(english) {
            self.refresh_mode_indicator();
            self.report_mode();
            self.request_caret_indicator(false, None);
        }
    }

    /// 跟上 Server 的全局模式（别的应用切过、点了悬浮状态条）：改状态、刷指示器，不再回报。
    /// `notify_caret` 只在轮询同步到远端切模式时为真，激活 / 获焦的初始同步由调用方统一对称触发。
    pub(super) fn adopt_mode(&self, english: bool, vietnamese: Option<bool>, notify_caret: bool) {
        let vietnamese = vietnamese.unwrap_or_else(|| self.mode_state.vietnamese());
        if (english != self.mode_state.english() || vietnamese != self.mode_state.vietnamese())
            && self.switch_mode(english)
        {
            if vietnamese && self.mode_state.third_enabled() {
                self.mode_state.set_vietnamese(true);
            }
            self.refresh_mode_indicator();
            if notify_caret && self.shared.foreground() {
                self.request_caret_indicator(false, None);
            }
        }
    }

    /// 向 Server 取一次全局模式跟上，顺路取回按键行为设置与菜单状态；没连着就什么都不做。
    pub(super) fn sync_mode_from_server(&self) {
        let reply = {
            let Ok(mut guard) = self.engine.try_borrow_mut() else {
                return;
            };
            guard.as_mut().map(|client| client.sync_mode())
        };
        match reply {
            Some(Ok(reply)) => {
                self.apply_input_settings(reply.input);
                self.apply_indicator_state(reply.indicator);
                if let Some(english) = reply.english {
                    self.adopt_mode(english, reply.vietnamese, false);
                }
            }
            Some(Err(error)) => {
                log(&format!(
                    "sync_mode_from_server failed, disconnecting and backing off reconnect: {error}"
                ));
                self.disconnect();
            }
            None => {}
        }
    }

    /// 用户点了任务栏中 / 英、按了系统 Ctrl + Space：只更新按钮，不回写 compartment（在它自己的 `OnChange` 里写会报
    /// 0x8000FFFF），报给 Server。
    fn follow_system_mode(&self, english: bool) {
        if self.switch_mode(english) {
            self.mode_state.notify();
            self.report_mode();
            self.request_caret_indicator(false, None);
        }
    }

    /// 两条路共用：先把组着的内容原样落定，再改状态。返回是否真的改了。
    ///
    /// 配置关掉了内置英文模式时什么都不做——切换键、语言栏按钮、悬浮状态条、任务栏转换模式四条入口
    /// 都汇到这里，一处拦住就再也进不了英文模式（见 issue #81）。
    fn switch_mode(&self, english: bool) -> bool {
        if !self.mode_state.enabled() {
            if english {
                log("内置英文模式已关闭，忽略切到英文");
            }
            return false;
        }
        self.commit_pending();
        self.mode_state.set_english(english);
        log(if english {
            "切到英文模式"
        } else {
            "切到中文模式"
        });
        true
    }

    /// 语言栏按钮换图标，写转换模式与输入法开关两条 compartment：开关跟着模式走（中文开、英文关），
    /// 系统的 Ctrl + Space 翻的就是它，对上了才能一按就切。
    pub(super) fn refresh_mode_indicator(&self) {
        self.mode_state.notify();
        let english = self.mode_state.english();
        let thread_mgr = self.thread_mgr.borrow().clone();
        if let Some(thread_mgr) = thread_mgr {
            mode::set_indicator(&thread_mgr, self.client_id.get(), english);
            mode::set_keyboard_open(&thread_mgr, self.client_id.get(), !english);
        }
    }

    /// 本线程得到 / 失去键盘焦点。失去：先把敲了一半的拼音原样落定。
    ///
    /// 切到别的应用（命令行、终端这类抢焦点的窗口）时 `ITfKeyEventSink::OnSetFocus` 不触发，
    /// 走的是 `ITfThreadFocusSink::OnKillThreadFocus`（见 [`crate::com::focus`]），两条路都进这里。
    /// 那边也落定的原因是：不落定的话拼音留在 Server 缓冲里，切回**同一个**应用时 Server 认作
    /// 同一会话、`ensure_focus` 不清缓冲，接着敲就接在旧拼音后面，候选窗口也一直挂着。
    /// 组句中才真有东西要落定（`commit_pending` 自己会判），没在组句时这条是空转。
    pub(super) fn set_focus(&self, foreground: bool) {
        if !foreground {
            self.commit_pending();
        }
        self.set_thread_focus(foreground);
    }

    /// 本线程得到 / 失去键盘焦点。得到：补连接，跟上全局模式（别的应用里可能刚切过）。
    pub(super) fn set_thread_focus(&self, foreground: bool) {
        if self.shared.foreground() == foreground {
            return;
        }
        self.shared.set_foreground(foreground);
        if !foreground {
            self.shared.clear_injected_shift();
            self.shared.set_private(false);
            self.last_focus_badge.set(None);
            self.invalidate_caret_probe();
            self.hide_caret_indicator();
        }
        if foreground {
            self.conversion_guard_until
                .set(Some(Instant::now() + CONVERSION_RESTORE_GUARD));
        }
        // AdviseKeyEventSink 会在 Activate 尚未准备好 thread_mgr 时同步获焦；连接由 Activate 随后补上。
        if foreground && self.thread_mgr.borrow().is_some() {
            self.ensure_connected();
            self.sync_mode_from_server();
            self.request_caret_indicator(true, None);
        }
    }

    /// 同线程内聚焦文档发生变化（`ITfThreadMgrEventSink::OnSetFocus`）：切进有效可编辑输入框时探测光标，
    /// 切离输入框或进入密码框时立即收起残留提示。
    pub(super) fn handle_doc_focus(&self, context: Option<ITfContext>) {
        if !self.shared.foreground() {
            return;
        }
        match context {
            Some(ctx) if !crate::com::context::keyboard_disabled(&ctx) => {
                self.request_caret_indicator(true, Some(ctx));
            }
            _ => {
                self.last_focus_badge.set(None);
                self.hide_caret_indicator();
            }
        }
    }

    /// 请求探测当前真实光标位置并请 Server 在光标上方短暂显示中 / 英状态。
    /// `is_focus` 为真时对同一上下文做 250 ms 去重；模式切换不受该去重限制。
    pub(super) fn request_caret_indicator(
        &self,
        is_focus: bool,
        context_override: Option<ITfContext>,
    ) {
        if !self
            .input_settings
            .get()
            .is_some_and(|input| input.caret_indicator)
            || !self.shared.foreground()
            || self.shared.composing()
            || self.shared.translating()
            || !self.engine.try_borrow().is_ok_and(|guard| guard.is_some())
        {
            return;
        }
        let context = context_override.or_else(|| self.focused_context());
        if let Some(ref ctx) = context
            && crate::com::context::keyboard_disabled(ctx)
        {
            self.last_focus_badge.set(None);
            self.hide_caret_indicator();
            return;
        }
        if is_focus {
            let ctx_key = context.as_ref().map_or(0, |ctx| ctx.as_raw() as usize);
            let now = Instant::now();
            if !should_probe_focus(self.last_focus_badge.get(), ctx_key, now) {
                return;
            }
            self.last_focus_badge.set(Some((ctx_key, now)));
        }
        let seq = self.next_caret_probe_seq();
        if let Some(ctx) = context {
            if let Err(error) = crate::com::edit::request_caret_probe(
                &ctx,
                self.client_id.get(),
                self.engine.clone(),
                self.shared.clone(),
                seq,
                self.caret_probe_seq.clone(),
            ) {
                log(&format!(
                    "caret probe edit session rejected, trying GUI caret fallback: {error}"
                ));
                if let Some(rect) = crate::com::edit::gui_caret_screen_rect(&ctx) {
                    self.send_caret_indicator(rect);
                }
            }
        } else if let Some(rect) = crate::com::edit::gui_caret_rect_for_current_thread() {
            self.send_caret_indicator(rect);
        }
    }

    fn next_caret_probe_seq(&self) -> u64 {
        let next = self.caret_probe_seq.get().wrapping_add(1);
        self.caret_probe_seq.set(next);
        next
    }

    /// 递增光标探测代次，使队列里尚未执行的旧异步探测会话立即失效。
    pub(super) fn invalidate_caret_probe(&self) {
        let _ = self.next_caret_probe_seq();
    }

    fn focused_context(&self) -> Option<ITfContext> {
        let thread_mgr = self.thread_mgr.try_borrow().ok()?.clone()?;
        let doc = unsafe { thread_mgr.GetFocus().ok()? };
        unsafe { doc.GetTop().ok() }
    }

    fn send_caret_indicator(&self, rect: ScreenRect) {
        let result = {
            let Ok(mut guard) = self.engine.try_borrow_mut() else {
                return;
            };
            guard.as_mut().map(|client| client.caret_indicator(rect))
        };
        if let Some(Err(error)) = result {
            log(&format!(
                "failed to send caret indicator, disconnecting for backoff reconnect: {error}"
            ));
            self.disconnect();
        }
    }

    /// 线程失焦或切离输入框时通知 Server 收起本会话触发的光标上方提示，并作废挂起的异步探测。
    pub(super) fn hide_caret_indicator(&self) {
        self.invalidate_caret_probe();
        if !self
            .input_settings
            .get()
            .is_some_and(|input| input.caret_indicator)
        {
            return;
        }
        let result = {
            let Ok(mut guard) = self.engine.try_borrow_mut() else {
                return;
            };
            guard
                .as_mut()
                .map(crate::client::EngineClient::hide_caret_indicator)
        };
        if let Some(Err(error)) = result {
            log(&format!(
                "failed to hide caret indicator, disconnecting for backoff reconnect: {error}"
            ));
            self.disconnect();
        }
    }

    /// 把用户切出的模式报给 Server，成为全局模式。
    pub(super) fn report_mode(&self) {
        let english = self.mode_state.english();
        let vietnamese = self.mode_state.vietnamese();
        let result = {
            let Ok(mut guard) = self.engine.try_borrow_mut() else {
                return;
            };
            guard
                .as_mut()
                .map(|client| client.mode_changed(english, vietnamese))
        };
        if let Some(Err(error)) = result {
            log(&format!(
                "failed to report input mode, disconnecting for backoff reconnect: {error}"
            ));
            self.disconnect();
        }
    }

    /// 挂上「转换模式」与「输入法开 / 关」的回调。
    pub(super) fn advise_mode_sinks(&self) {
        let Some(thread_mgr) = self.thread_mgr.borrow().clone() else {
            return;
        };
        let advice = sink::advise(&thread_mgr);
        *self.mode_sinks.borrow_mut() = advice;
    }

    pub(super) fn unadvise_mode_sinks(&self) {
        let advice = std::mem::take(&mut *self.mode_sinks.borrow_mut());
        sink::unadvise(advice);
    }

    /// 转换模式 compartment 被系统或别的程序改了：读回 `NATIVE` 位，与当前不同才跟着切
    /// （相同是自己那次写触发的，防回环）。
    ///
    /// 模式是全局的，只认前台线程的改动：后台进程（浏览器预启动的进程、刚起还没出窗口的应用）收到的写入
    /// 不是用户操作，跟了就会把所有应用一起切成英文。激活后、得到焦点后的最初一瞬也不算，
    /// 那是 msctf 在把 profile 存的转换模式写回来。
    pub(super) fn sync_from_conversion_mode(&self) {
        if let Some(until) = self.conversion_guard_until.get()
            && Instant::now() < until
        {
            log("ignored conversion mode restored by msctf right after activation or focus");
            return;
        }
        let Some(thread_mgr) = self.thread_mgr.borrow().clone() else {
            return;
        };
        let Ok(compartment) = mode::conversion_compartment(&thread_mgr) else {
            return;
        };
        let english = mode::is_english(&compartment);
        if english == self.mode_state.english() {
            return;
        }
        if !self.shared.foreground() {
            log(&format!(
                "ignored conversion mode change in a background thread, english={english}"
            ));
            return;
        }
        log(&format!(
            "following conversion mode change in the foreground thread, english={english}"
        ));
        self.follow_system_mode(english);
    }

    /// 系统的「输入法/非输入法切换」（缺省 Ctrl + Space）翻了输入法开关：关 = 英文、开 = 中文，与微软拼音一致。
    /// 这个热键的 Space 被系统截走，按着的 Ctrl 抬起时别再当成单击。
    pub(super) fn sync_from_keyboard_open(&self) {
        self.key_tap.cancel();
        let Some(thread_mgr) = self.thread_mgr.borrow().clone() else {
            return;
        };
        let Ok(compartment) = mode::openclose_compartment(&thread_mgr) else {
            return;
        };
        let english = !mode::is_keyboard_open(&compartment);
        if english != self.mode_state.english() {
            log(&format!(
                "输入法开关变了（系统 Ctrl + Space），english={english}"
            ));
            self.follow_system_mode(english);
        }
    }

    pub(super) fn add_lang_bar_item(&self) {
        let button = ModeButton::create(self.mode_state.clone());
        let thread_mgr = self.thread_mgr.borrow().clone();
        if let Some(thread_mgr) = thread_mgr {
            match thread_mgr.cast::<ITfLangBarItemMgr>() {
                Ok(mgr) => {
                    if let Err(error) = unsafe { mgr.AddItem(&button) } {
                        log(&format!("failed to register mode indicator: {error}"));
                    }
                }
                Err(error) => log(&format!("failed to query ITfLangBarItemMgr: {error}")),
            }
        }
        *self.mode_button.borrow_mut() = Some(button);
    }

    pub(super) fn remove_lang_bar_item(&self) {
        let button = self.mode_button.borrow_mut().take();
        let thread_mgr = self.thread_mgr.borrow().clone();
        if let (Some(button), Some(thread_mgr)) = (button, thread_mgr)
            && let Ok(mgr) = thread_mgr.cast::<ITfLangBarItemMgr>()
        {
            let _ = unsafe { mgr.RemoveItem(&button) };
        }
    }
}

/// 聚焦触发是否应发起一次光标探测：同一上下文在去重窗口内连发多个焦点事件时合并为一次。
fn should_probe_focus(last: Option<(usize, Instant)>, ctx_key: usize, now: Instant) -> bool {
    match last {
        Some((prev_key, prev_at)) if prev_key == ctx_key => {
            now.saturating_duration_since(prev_at) >= FOCUS_DEDUP_WINDOW
        }
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use windows::core::ComObject;

    use super::super::TextService;
    use super::should_probe_focus;

    /// 组句中被切走（点到命令行这类抢焦点的窗口）而 Server 又连不上：本地组句状态也得清掉。
    /// 不清的话 `would_eat` 一直当在组句、功能键全被吃掉，看着就是「输入法停了」。
    /// 连得上时 `commit_pending` 还会把拼音原样落进文档，那条走
    /// `service/document.rs` 与 Server 侧 `focus_leave_commits_raw_pinyin`，不在这里重复。
    #[test]
    fn losing_focus_while_composing_clears_the_local_state() {
        let service: ComObject<TextService> = TextService::new().into();
        service.shared.set_composing(true);
        service.set_focus(false);
        assert!(
            !service.shared.composing(),
            "失焦后不该还当作在组句，否则功能键一直被吃掉"
        );
    }

    #[test]
    fn focus_probe_deduplicates_same_context_within_window() {
        let base = Instant::now();
        assert!(should_probe_focus(None, 0x1000, base));
        // 同一上下文在 250 ms 内连发 Activate / OnSetThreadFocus / OnSetFocus 应合并
        assert!(!should_probe_focus(
            Some((0x1000, base)),
            0x1000,
            base + Duration::from_millis(100),
        ));
        // 切到不同上下文立即放行
        assert!(should_probe_focus(
            Some((0x1000, base)),
            0x2000,
            base + Duration::from_millis(50),
        ));
        // 超过去重窗口后重新允许
        assert!(should_probe_focus(
            Some((0x1000, base)),
            0x1000,
            base + Duration::from_millis(300),
        ));
    }

    #[test]
    fn caret_probe_seq_invalidates_older_probes() {
        let service: ComObject<TextService> = TextService::new().into();
        let first = service.next_caret_probe_seq();
        assert_eq!(service.caret_probe_seq.get(), first);
        // 切离输入框 / 失焦收起后，之前排队中的探测序号必须失效
        service.hide_caret_indicator();
        assert_ne!(service.caret_probe_seq.get(), first);
        let second = service.next_caret_probe_seq();
        assert_ne!(second, first);
        service.invalidate_caret_probe();
        assert_ne!(service.caret_probe_seq.get(), second);
    }
}
