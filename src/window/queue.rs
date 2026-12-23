use super::*;
use std::collections::VecDeque;
#[derive(Default)]
pub(super) struct Queue {
    waiting: VecDeque<(Vec<PathBuf>, PathBuf)>,
    pub(super) verify: bool,
    report: VecDeque<String>,
}
impl Queue {
    pub(super) fn len(&self) -> usize {
        self.waiting.len()
    }
    pub(super) fn record(&mut self, summary: &str) {
        self.report.push_front(summary.chars().take(180).collect());
        self.report.truncate(20);
    }
    fn push(&mut self, files: Vec<PathBuf>, dir: PathBuf) -> bool {
        if self.waiting.len() >= 12 || files.is_empty() {
            return false;
        }
        let cost = |paths: &[PathBuf], target: &PathBuf| {
            paths
                .iter()
                .map(|p| p.as_os_str().len() + 48)
                .sum::<usize>()
                + target.as_os_str().len()
        };
        let used = self.waiting.iter().map(|(f, d)| cost(f, d)).sum::<usize>();
        if cost(&files, &dir) + used > 524288 {
            return false;
        }
        self.waiting.push_back((files, dir));
        true
    }
}
impl AppState {
    pub(super) fn enqueue(&mut self, hwnd: HWND, files: Vec<PathBuf>, dir: PathBuf) {
        if self.jobs.push(files, dir) {
            self.show_toast(hwnd, format!("В очереди копирования · {}", self.jobs.len()));
        } else {
            self.show_toast(hwnd, crate::lang::t("Очередь заполнена","Queue full"));
        }
    }
    pub(super) fn next_copy(&mut self, hwnd: HWND) {
        if self.active_file_op.is_some() {
            return;
        }
        let Some((files, dir)) = self.jobs.waiting.pop_front() else {
            return;
        };
        self.launch_bg_file_op(
            hwnd,
            crate::lang::t("Копирование","Copying"),
            false,
            true,
            move |op_id, prog| {
                let r = copy_or_move_paths_with_progress(&files, &dir, false, Some(&prog));
                let msg = format!(
                    "{} · выполнено {} · ошибок {} {} {}",
                    dir.display(),
                    r.completed,
                    r.partial_errors,
                    if r.cancelled { crate::lang::t("отменено","cancelled") } else { "" },
                    r.first_error.unwrap_or_default()
                );
                AsyncFileOpOutcome {
                    op_id,
                    toast_msg: Some(msg),
                    clipboard_text: None,
                    clear_clipboard_hdrop: None,
                    reload_active: true,
                    reload_other_pane: None,
                    refresh_drives: false,
                }
            },
        );
    }
    pub(super) unsafe fn queue_menu(&mut self, hwnd: HWND) {
        let Ok(menu) = CreatePopupMenu() else { return };
        if let Some(op) = self.active_file_op.as_ref().filter(|op| op.cancellable) {
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                1,
                if op.progress.paused.load(Ordering::Relaxed) {
                    crate::lang::wide(w!("Продолжить"),w!("Resume"))
                } else {
                    crate::lang::wide(w!("Пауза"),w!("Pause"))
                },
            );
            let _ = AppendMenuW(menu, MF_STRING, 2, crate::lang::wide(w!("Отменить текущую операцию"),w!("Cancel current operation")));
        }
        let _ = AppendMenuW(
            menu,
            if self.jobs.verify {
                MF_CHECKED
            } else {
                MF_STRING
            },
            3,
            crate::lang::wide(w!("Сверять содержимое новых копий"),w!("Verify new copies")),
        );
        let _ = AppendMenuW(menu, MF_STRING, 4, crate::lang::wide(w!("Очистить очередь ожидания"),w!("Clear waiting queue")));
        let _ = AppendMenuW(menu, MF_STRING, 5, crate::lang::wide(w!("Отчёт за сеанс"),w!("Session report")));
        for (items, path) in &self.jobs.waiting {
            let label = windows::core::HSTRING::from(
                format!("{} → {}", items.len(), path.display()).replace('&', "&&"),
            );
            let _ = AppendMenuW(menu, MF_GRAYED, 0, &label);
        }
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let id = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        )
        .0;
        let _ = DestroyMenu(menu);
        match id {
            1 => {
                if let Some(op) = &self.active_file_op {
                    op.progress.paused.fetch_xor(true, Ordering::Relaxed);
                }
            }
            2 => {
                if let Some(op) = &self.active_file_op {
                    op.progress.cancel.store(true, Ordering::Relaxed);
                }
            }
            3 => self.jobs.verify ^= true,
            4 => self.jobs.waiting.clear(),
            5 => {
                let text = self
                    .jobs
                    .report
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n");
                MessageBoxW(
                    hwnd,
                    &windows::core::HSTRING::from(if text.is_empty() {
                        crate::lang::t("Нет операций","No operations").to_owned()
                    } else {
                        text
                    }),
                    crate::lang::wide(w!("Последние операции"),w!("Recent operations")),
                    MB_OK,
                );
            }
            _ => {}
        }
    }
}
#[test]
fn bounded_queue() {
    let mut q = Queue::default();
    for _ in 0..12 {
        assert!(q.push(vec!["one".into()], "dest".into()))
    }
    assert!(!q.push(vec!["overflow".into()], "dest".into()));
    assert_eq!(q.len(), 12);
    for i in 0..50 {
        q.record(&i.to_string());
    }
    assert_eq!(q.report.len(), 20);
}
