//! 테스트들이 함께 쓰는 도우미. 가짜 폴더와 가짜 로그인만 만든다.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use ai_account_switcher::win::{base64url_encode, new_id};
use ai_account_switcher::Time;
use chrono::TimeZone;

/// 테스트 하나가 쓰는 임시 폴더. 끝나면 지운다.
pub struct TempRoot(PathBuf);

impl TempRoot {
    pub fn new() -> Self {
        let path = std::env::temp_dir().join("ai-account-switcher-tests").join(new_id());
        std::fs::create_dir_all(&path).expect("임시 폴더를 만들지 못했습니다");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 테스트의 기준 시각. 2026-12-18 10:00 (UTC+9).
pub fn start() -> Time {
    chrono::FixedOffset::east_opt(9 * 3600).unwrap().with_ymd_and_hms(2026, 12, 18, 10, 0, 0).unwrap()
}

pub fn hours(count: i64) -> chrono::Duration {
    chrono::Duration::hours(count)
}

pub fn days(count: i64) -> chrono::Duration {
    chrono::Duration::days(count)
}

/// 이 PC 의 시간대로 본 "HH:mm".
pub fn local_time(time: Time) -> String {
    time.with_timezone(&chrono::Local).format("%H:%M").to_string()
}

/// 이 PC 의 시간대로 본 "M/d (요일) HH:mm".
pub fn local_day_time(time: Time) -> String {
    let local = time.with_timezone(&chrono::Local);
    let weekday = match local.format("%a").to_string().as_str() {
        "Mon" => "월",
        "Tue" => "화",
        "Wed" => "수",
        "Thu" => "목",
        "Fri" => "금",
        "Sat" => "토",
        _ => "일",
    };
    format!("{} ({weekday}) {}", local.format("%-m/%-d"), local.format("%H:%M"))
}

fn encode(text: &str) -> String {
    base64url_encode(text.as_bytes())
}

/// 가짜 토큰으로 auth.json 과 같은 모양을 만든다.
pub fn make_auth(email: &str, account_id: &str, plan: &str, access_expiry: Option<Time>) -> Vec<u8> {
    let payload = serde_json::json!({
        "email": email,
        "sub": format!("auth0|{email}"),
        "https://api.openai.com/auth": {
            "chatgpt_plan_type": plan,
            "chatgpt_user_id": format!("user-{email}"),
            "chatgpt_account_id": account_id,
        },
    });
    let header = encode("{\"alg\":\"none\"}");
    let jwt = format!("{header}.{}.signature", encode(&payload.to_string()));

    // 기한을 주면 access token 도 exp 를 가진 JWT 모양으로 만든다
    let access = match access_expiry {
        Some(expiry) => format!("{header}.{}.access-{email}", encode(&format!("{{\"exp\":{}}}", expiry.timestamp()))),
        None => format!("access-{email}"),
    };
    serde_json::json!({
        "auth_mode": "chatgpt",
        "OPENAI_API_KEY": null,
        "tokens": { "id_token": jwt, "access_token": access, "refresh_token": "refresh-1", "account_id": account_id },
        "last_refresh": "2026-01-01T00:00:00Z",
    })
    .to_string()
    .into_bytes()
}
