use crate::core::models::LogEntry;
use chrono::Local;
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, RwLock};
use tokio::sync::broadcast;

const MAX_LOG_ENTRIES: usize = 500;

pub struct AppLogger {
    entries: RwLock<VecDeque<LogEntry>>,
    tx: broadcast::Sender<LogEntry>,
    file_path: Option<PathBuf>,
    file_lock: Mutex<()>,
}

impl AppLogger {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(256);
        Self {
            entries: RwLock::new(VecDeque::with_capacity(MAX_LOG_ENTRIES)),
            tx,
            file_path: None,
            file_lock: Mutex::new(()),
        }
    }

    pub fn with_log_file(path: PathBuf) -> Self {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let (tx, _) = broadcast::channel(256);
        Self {
            entries: RwLock::new(VecDeque::with_capacity(MAX_LOG_ENTRIES)),
            tx,
            file_path: Some(path),
            file_lock: Mutex::new(()),
        }
    }

    pub fn push(&self, level: &str, module: &str, message: impl Into<String>) {
        let entry = LogEntry {
            timestamp: Local::now().format("%H:%M:%S").to_string(),
            level: level.to_uppercase(),
            module: module.to_string(),
            message: message.into(),
        };
        if let Ok(mut guard) = self.entries.write() {
            if guard.len() >= MAX_LOG_ENTRIES {
                guard.pop_front();
            }
            guard.push_back(entry.clone());
        }
        if let Some(ref path) = self.file_path {
            if let Ok(_lock) = self.file_lock.lock() {
                if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
                    let _ = writeln!(
                        f,
                        "{} [{}] [{}] {}",
                        entry.timestamp, entry.level, entry.module, entry.message
                    );
                }
            }
        }
        let _ = self.tx.send(entry);
    }

    pub fn info(&self, module: &str, message: impl Into<String>) {
        self.push("INFO", module, message);
    }

    pub fn warn(&self, module: &str, message: impl Into<String>) {
        self.push("WARN", module, message);
    }

    pub fn error(&self, module: &str, message: impl Into<String>) {
        self.push("ERROR", module, message);
    }

    pub fn snapshot(&self) -> Vec<LogEntry> {
        self.entries
            .read()
            .map(|guard| guard.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.entries.write() {
            guard.clear();
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<LogEntry> {
        self.tx.subscribe()
    }
}

impl Default for AppLogger {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_caps_and_clears() {
        let logger = AppLogger::new();
        for i in 0..520 {
            logger.info("测试", format!("line {i}"));
        }
        let snap = logger.snapshot();
        assert_eq!(snap.len(), MAX_LOG_ENTRIES);
        assert_eq!(snap.first().unwrap().message, "line 20");
        logger.clear();
        assert!(logger.snapshot().is_empty());
    }
}
