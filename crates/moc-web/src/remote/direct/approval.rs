//! 直连按首个申请的到期时间唤醒；隧道复用连接器的过期检查。

use axum::http::HeaderMap;
use axum::response::Response;

use super::Route;

impl crate::remote::Remote {
    pub(in crate::remote) async fn direct_login(
        &self,
        route: &Route,
        path: &str,
        headers: &HeaderMap,
        supplied: &str,
    ) -> Response {
        let mut direct = self.direct.lock().await;
        let result = direct.login(route, path, headers, supplied);
        if !direct.timer_active && direct.approvals.next_deadline().is_some() {
            direct.timer_active = true;
            // 同一轮申请共用定时器；等待期间不持有实例租约。
            let state = std::sync::Arc::downgrade(&self.direct);
            let stop = direct.stop.clone();
            moc_shared::task::spawn(async move {
                loop {
                    let Some(direct) = state.upgrade() else {
                        return;
                    };
                    let next = {
                        let mut direct = direct.lock().await;
                        if stop.is_cancelled() {
                            return;
                        }
                        direct.approvals.expire();
                        let next = direct.approvals.next_deadline();
                        direct.timer_active = next.is_some();
                        next
                    };
                    drop(direct);
                    let Some(deadline) = next else { return };
                    tokio::select! {
                        _ = stop.cancelled() => return,
                        _ = tokio::time::sleep_until(deadline) => {}
                    }
                }
            });
        }
        result
    }
}
