//! 任务会话的公共部分：编号、当前任务与「终止中」标记。
//!
//! 下载与转换各自还需要不同的结束信号 (结果对象 vs 批次完成标志)，但「谁在跑、
//! 是否已经点了终止、旧编号要丢弃、结束只收一次」是同一套规则，集中在这里维护。

/// 一次任务的公共状态。
#[derive(Default)]
pub struct SessionCore {
    next_id: u64,
    active: Option<u64>,
    terminating: bool,
}

impl SessionCore {
    /// 开始新任务：分配新编号，清掉上一次的终止标记。
    pub fn start(&mut self) -> u64 {
        self.next_id = self.next_id.wrapping_add(1);
        self.active = Some(self.next_id);
        self.terminating = false;
        self.next_id
    }

    pub fn active(&self) -> Option<u64> {
        self.active
    }

    /// 用户已点终止、但任务还在收尾。
    pub fn is_terminating(&self) -> bool {
        self.terminating
    }

    /// 点「终止」：没有任务或已在终止中时返回 `false`。
    pub fn request_cancel(&mut self) -> bool {
        if self.active.is_none() || self.terminating {
            return false;
        }
        self.terminating = true;
        true
    }

    /// 收尾兜底：任务号与终止标记一起清掉；重复调用无副作用。
    pub fn finish(&mut self) {
        self.active = None;
        self.terminating = false;
    }
}

#[cfg(test)]
mod tests {
    use super::SessionCore;

    #[test]
    fn start_advances_the_id_and_resets_the_cancel_flag() {
        let mut core = SessionCore::default();
        assert!(core.active().is_none());
        let first = core.start();
        assert_eq!(core.active(), Some(first));
        assert!(!core.is_terminating());

        assert!(core.request_cancel());
        assert!(core.is_terminating());
        assert!(!core.request_cancel(), "重复点终止不再生效");

        let second = core.start();
        assert_ne!(first, second);
        assert_eq!(core.active(), Some(second));
        assert!(!core.is_terminating(), "新任务必须从干净状态开始");
    }

    #[test]
    fn cancel_requires_an_active_task() {
        let mut core = SessionCore::default();
        assert!(!core.request_cancel(), "没有任务时终止无效");
        let id = core.start();
        core.finish();
        assert_eq!(core.active(), None);
        assert!(!core.request_cancel(), "任务结束后终止无效");
        assert_ne!(id, 0);
    }
}

/// 进度信号：生产端 `bump` 一次，UI 侧的 `changed()` 只被唤醒一次。
///
/// 高频进度不逐条发消息，值仍放在共享快照里；watch 只负责「有变化」，
/// 读的时候自然合并成最新一帧，空闲时不会像 100ms 定时器那样反复唤醒。
#[derive(Clone, Default)]
pub struct ProgressSignal {
    sender: std::sync::Arc<tokio::sync::watch::Sender<u64>>,
}

impl ProgressSignal {
    pub fn bump(&self) {
        self.sender
            .send_modify(|revision| *revision = revision.wrapping_add(1));
    }

    pub fn subscribe(&self) -> ProgressReceiver {
        ProgressReceiver {
            receiver: self.sender.subscribe(),
        }
    }
}

pub struct ProgressReceiver {
    receiver: tokio::sync::watch::Receiver<u64>,
}

impl ProgressReceiver {
    /// 等到下一次 `bump`；发送端消失时返回 `false`。
    pub async fn changed(&mut self) -> bool {
        self.receiver.changed().await.is_ok()
    }
}

#[cfg(test)]
mod signal_tests {
    use super::ProgressSignal;

    #[tokio::test]
    async fn a_bump_wakes_the_receiver_once_per_change() {
        let signal = ProgressSignal::default();
        let mut receiver = signal.subscribe();
        signal.bump();
        assert!(receiver.changed().await);
        signal.bump();
        assert!(receiver.changed().await);
    }
}
