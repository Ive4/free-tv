use crate::{media::PreparedMedia, PluginError};
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, sync::Mutex};

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Stage {
    Plugin,
    Resolve,
    Media,
    Player,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Status {
    NotRun,
    Passed,
    Failed,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Step {
    stage: Stage,
    status: Status,
    message: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackDiagnosis {
    request_id: String,
    steps: [Step; 4],
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum PlayerEvent {
    Playing,
    DecodeFailed,
    NetworkFailed,
    Unsupported,
    Failed,
}

impl PlaybackDiagnosis {
    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    pub fn attachment_steps(&self) -> serde_json::Value {
        serde_json::Value::Array(
            self.steps
                .iter()
                .map(|step| {
                    let mut value = serde_json::json!({"stage": step.stage, "status": step.status});
                    if let Some(code) = step
                        .message
                        .strip_prefix("请求返回 HTTP ")
                        .and_then(|code| code.parse::<u16>().ok())
                        .filter(|code| (400..=599).contains(code))
                    {
                        value["httpStatus"] = serde_json::json!(code);
                    }
                    value
                })
                .collect(),
        )
    }

    pub(crate) fn new(request_id: &str) -> Self {
        Self {
            request_id: request_id.into(),
            steps: [Stage::Plugin, Stage::Resolve, Stage::Media, Stage::Player].map(|stage| Step {
                stage,
                status: Status::NotRun,
                message: "未执行".into(),
            }),
        }
    }

    pub(crate) fn pass(&mut self, stage: Stage, message: &str) {
        self.set(stage, Status::Passed, message.into());
    }

    pub(crate) fn fail(&mut self, stage: Stage, error: &PluginError) {
        if error.code == "CANCELLED" {
            return;
        }
        let status = error
            .details
            .as_ref()
            .and_then(|details| details["status"].as_u64())
            .filter(|status| (400..=599).contains(status));
        let message = if let Some(status) = status {
            format!("请求返回 HTTP {status}")
        } else {
            match error.code.as_str() {
                "AUTH_REQUIRED" => "需要登录",
                "AUTH_EXPIRED" => "登录或媒体地址已过期",
                "INTERACTION_REQUIRED" => "需要用户确认或选择",
                "CONTENT_LOCKED" => "内容受访问限制",
                "NOT_FOUND" => "资源不存在",
                "TIMEOUT" => "操作超时",
                "NETWORK" => "网络读取失败",
                "RATE_LIMITED" => "请求通道繁忙",
                "UPSTREAM_CHANGED" => "上游数据格式已变更",
                "UPSTREAM_ERROR" => "上游请求失败",
                "UNSUPPORTED" => "当前路径无法处理此内容",
                "INVALID_ARGUMENT" => "输入或返回数据无效",
                _ => "此阶段执行失败",
            }
            .into()
        };
        self.set(stage, Status::Failed, message);
    }

    pub(crate) fn fail_preparation(&mut self, error: &PluginError) {
        if let Some(step) = self.steps[..3]
            .iter()
            .find(|step| step.status != Status::Passed)
        {
            self.fail(step.stage, error);
        }
    }

    pub(crate) fn progress(&self) -> usize {
        self.steps
            .iter()
            .map(|step| match step.status {
                Status::Passed => 2,
                Status::Failed => 1,
                Status::NotRun => 0,
            })
            .sum()
    }

    fn set(&mut self, stage: Stage, status: Status, message: String) {
        self.steps[stage as usize] = Step {
            stage,
            status,
            message,
        };
    }

    fn player_event(&mut self, event: PlayerEvent) {
        if matches!(event, PlayerEvent::Playing) {
            self.pass(Stage::Media, "播放器已收到可播放数据");
            self.pass(Stage::Player, "已经起播");
        } else if self.steps[Stage::Media as usize].status != Status::Failed {
            let message = match event {
                PlayerEvent::DecodeFailed => "播放器解码失败",
                PlayerEvent::NetworkFailed => "播放器读取中断",
                PlayerEvent::Unsupported => "播放器不支持此媒体",
                PlayerEvent::Failed => "播放器未能继续播放",
                PlayerEvent::Playing => unreachable!(),
            };
            self.set(Stage::Player, Status::Failed, message.into());
        }
    }
}

struct Entry {
    session: Option<(String, u64)>,
    diagnosis: PlaybackDiagnosis,
}

#[derive(Default)]
pub(crate) struct Diagnostics(Mutex<VecDeque<Entry>>);

impl Diagnostics {
    pub(crate) fn save(&self, diagnosis: PlaybackDiagnosis, media: Option<&PreparedMedia>) {
        let session = media.map(|media| (media.session_id.clone(), media.version));
        let mut entries = self.0.lock().unwrap();
        entries.retain(|entry| entry.diagnosis.request_id != diagnosis.request_id);
        if entries.len() == 128 {
            entries.pop_front();
        }
        entries.push_back(Entry { session, diagnosis });
    }

    pub(crate) fn get(&self, request_id: &str) -> Option<PlaybackDiagnosis> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .find(|entry| entry.diagnosis.request_id == request_id)
            .map(|entry| entry.diagnosis.clone())
    }

    pub(crate) fn update(
        &self,
        session_id: &str,
        version: u64,
        apply: impl FnOnce(&mut PlaybackDiagnosis),
    ) -> Option<PlaybackDiagnosis> {
        let mut entries = self.0.lock().unwrap();
        let entry = entries.iter_mut().rev().find(|entry| {
            entry
                .session
                .as_ref()
                .is_some_and(|(id, current)| id == session_id && *current == version)
        })?;
        apply(&mut entry.diagnosis);
        Some(entry.diagnosis.clone())
    }

    pub(crate) fn observe_read(&self, session_id: &str, version: u64, result: crate::Result<()>) {
        self.update(session_id, version, |diagnosis| match result {
            Ok(()) if diagnosis.steps[Stage::Media as usize].status == Status::NotRun => {
                diagnosis.pass(Stage::Media, "媒体已读取");
            }
            Err(error) => diagnosis.fail(Stage::Media, &error),
            Ok(()) => {}
        });
    }

    pub(crate) fn player_event(
        &self,
        session_id: &str,
        version: u64,
        event: PlayerEvent,
    ) -> Option<PlaybackDiagnosis> {
        self.update(session_id, version, |diagnosis| {
            diagnosis.player_event(event)
        })
    }

    pub(crate) fn for_session(&self, session_id: &str, version: u64) -> Option<PlaybackDiagnosis> {
        self.update(session_id, version, |_| {})
    }

    pub(crate) fn open_input(&self, request_id: &str, media: &PreparedMedia) {
        let mut diagnosis = PlaybackDiagnosis::new(request_id);
        diagnosis.pass(Stage::Resolve, "媒体入口已就绪");
        self.save(diagnosis, Some(media));
    }

    pub(crate) fn select_file(&self, request_id: &str, media: &PreparedMedia) {
        if let Some(mut diagnosis) = self.get(request_id) {
            diagnosis.set(Stage::Media, Status::NotRun, "等待播放器读取".into());
            self.save(diagnosis, Some(media));
        } else {
            self.open_input(request_id, media);
        }
    }
}
