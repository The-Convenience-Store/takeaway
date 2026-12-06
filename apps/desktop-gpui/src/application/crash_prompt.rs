//! After a crash that wasn't sent (a stable build with error reports off), the next launch asks
//! once whether to send that one report.

use desktop_runtime::RuntimeHandle;
use gpui::{AnyWindowHandle, AppContext, AsyncApp, PromptButton, PromptLevel};

use crate::telemetry;

const SEND: usize = 0;
const ALWAYS_SEND: usize = 2;

pub(super) async fn offer(window: AnyWindowHandle, runtime: RuntimeHandle, cx: &mut AsyncApp) {
    let Some(crash) = telemetry::take_pending_crash() else {
        return;
    };
    let Ok(answer) = cx.update_window(window, |_, window, cx| {
        let t = |msgid| crate::i18n::t(msgid, cx);
        // A native alert has no checkbox, so "Always send" is its third button.
        window.prompt(
            PromptLevel::Info,
            t("Takeaway quit unexpectedly."),
            Some(t(
                "Send a report to help us fix it? It has no meeting content.",
            )),
            &[
                PromptButton::ok(t("Send")),
                PromptButton::cancel(t("Don't send")),
                PromptButton::new(t("Always send")),
            ],
            cx,
        )
    }) else {
        return;
    };
    match answer.await {
        Ok(SEND) => telemetry::send_crash(crash),
        Ok(ALWAYS_SEND) => {
            telemetry::send_crash(crash);
            telemetry::always_send_error_reports(&runtime).await;
        }
        _ => {}
    }
}
