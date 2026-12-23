//! Codex 의 auth.json 을 읽어 어느 계정의 로그인인지 가려낸다.

use chrono::TimeZone;
use serde_json::Value;

use crate::win::{base64url_decode, hex_upper, sha256};
use crate::Time;

/// auth.json 에서 읽어 낸 계정 식별 정보. 토큰 값은 담지 않는다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthInfo {
    pub identity: String,
    pub label: String,
    pub email: Option<String>,
    pub plan: Option<String>,
}

/// 사용량 조회에 싣는 토큰. 로그와 화면에 내보내지 않는다.
#[derive(Clone, PartialEq, Eq)]
pub struct BearerToken {
    pub token: String,
    pub account_id: Option<String>,
    pub expires_at: Option<Time>,
}

impl BearerToken {
    /// 기한이 지났는지. 기한을 모르면 서버 응답으로 판단한다.
    pub fn expired(&self, now: Time) -> bool {
        self.expires_at.is_some_and(|at| at <= now)
    }
}

// id_token 안에서 ChatGPT 계정 정보를 담는 claim 이름
const AUTH_CLAIM: &str = "https://api.openai.com/auth";

// API 키 계정을 구분하는 해시 길이(16진수 글자 수)
const KEY_HASH_LENGTH: usize = 16;

// 화면에 보여 주는 API 키 끝자리 수
const KEY_TAIL_LENGTH: usize = 4;

/// 계정을 알아낼 수 없으면 None 을 돌려준다.
pub fn parse(json: &[u8]) -> Option<AuthInfo> {
    let root: Value = serde_json::from_slice(json).ok()?;
    let root = root.as_object()?;

    // #01. ChatGPT 로그인
    if let Some(info) = root.get("tokens").filter(|t| t.is_object()).and_then(from_tokens) {
        return Some(info);
    }

    // #02. API 키 로그인
    let key = root.get("OPENAI_API_KEY")?.as_str()?;
    if key.trim().is_empty() {
        return None;
    }

    let hash = &hex_upper(&sha256(key.as_bytes()))[..KEY_HASH_LENGTH];
    let count = key.chars().count();
    let tail: String = key.chars().skip(count.saturating_sub(KEY_TAIL_LENGTH)).collect();
    Some(AuthInfo {
        identity: format!("apikey:{hash}"),
        label: format!("API 키 …{tail}"),
        email: None,
        plan: Some("api key".into()),
    })
}

/// 사용량 조회에 쓸 access token 을 꺼낸다. API 키 로그인이면 None.
pub fn read_bearer(json: &[u8]) -> Option<BearerToken> {
    let root: Value = serde_json::from_slice(json).ok()?;
    let tokens = root.as_object()?.get("tokens")?.as_object()?;
    let token = tokens.get("access_token")?.as_str().filter(|t| !t.is_empty())?;
    Some(BearerToken {
        token: token.to_owned(),
        account_id: tokens.get("account_id").and_then(Value::as_str).map(str::to_owned),
        expires_at: read_expiry(token),
    })
}

// access token 의 exp claim. JWT 가 아니거나 못 읽으면 None 이고, 그때는 서버 응답으로 판단한다.
fn read_expiry(jwt: &str) -> Option<Time> {
    let payload: Value = serde_json::from_slice(&decode_jwt_payload(jwt)?).ok()?;
    let seconds = payload.as_object()?.get("exp")?.as_i64()?;
    chrono::Utc.timestamp_opt(seconds, 0).single().map(|t| t.fixed_offset())
}

fn from_tokens(tokens: &Value) -> Option<AuthInfo> {
    let mut account_id = text(tokens, "account_id");
    let (mut email, mut plan, mut user_id) = (None, None, None);

    // #01. id_token 의 payload 에서 이메일 · 요금제 · 사용자 ID 를 읽는다.
    //      payload 를 못 읽어도 account_id 만으로 구분한다.
    let payload = text(tokens, "id_token")
        .and_then(|jwt| decode_jwt_payload(&jwt))
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .filter(Value::is_object);
    if let Some(p) = payload {
        email = text(&p, "email");
        user_id = text(&p, "sub");
        if let Some(auth) = p.get(AUTH_CLAIM).filter(|a| a.is_object()) {
            plan = text(auth, "chatgpt_plan_type");
            user_id = text(auth, "chatgpt_user_id").or(user_id);
            account_id = account_id.or_else(|| text(auth, "chatgpt_account_id"));
        }
    }

    // #02. 같은 사람의 개인 · 팀 작업 공간은 account_id 로 갈린다
    let who = user_id.or_else(|| email.clone());
    if who.is_none() && account_id.is_none() {
        return None;
    }

    let identity = format!(
        "chatgpt:{}:{}",
        who.as_deref().map(str::to_lowercase).unwrap_or_default(),
        account_id.as_deref().unwrap_or_default()
    );
    let label = email.clone().or(account_id).or(who)?;
    Some(AuthInfo { identity, label, email, plan })
}

fn decode_jwt_payload(jwt: &str) -> Option<Vec<u8>> {
    base64url_decode(jwt.split('.').nth(1)?)
}

fn text(object: &Value, name: &str) -> Option<String> {
    object.get(name)?.as_str().map(str::to_owned)
}
