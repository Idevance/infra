//! Bootstrap Application Service（WP-BOOTSTRAP-01 / SIMPLIFY）：顺序
//! 执行初始化步骤、逐步持久化状态、失败后由用户显式触发恢复。
//!
//! 业务编排全部在此层（HTTP handler 只做提取与错误映射）。
//!
//! ## 设计边界（SIMPLIFY）
//!
//! - Bootstrap 按**单实例、单请求、顺序执行**实现。
//! - **不保证**并发 Bootstrap 请求安全、不保证多 IAM 实例同时执行安全
//!   （无候选仲裁窗口、无执行权/租约/Fencing、无应用层事务强制终止）。
//! - 服务器重启**不会**自动恢复；用户再次访问同一 Bootstrap URL 显式
//!   触发后，读取既有记录继续未完成的步骤。
//! - 每个 Step 独立完成并立即持久化状态；数据库使用正常的短事务，
//!   跨服务调用（token-service）在事务之外。
//!
//! ```text
//! 首次请求：创建 init request（running）→ S01..S07 顺序执行
//!           每步完成立即持久化 → 全部完成 → completed（此后 404）
//! 恢复请求：读取既有记录 → 跳过 completed → 继续未完成步骤
//! 步骤失败：记录 failed + 安全错误摘要 → 用户修复后显式重试
//! ```
//!
//! 恢复语义：S02 完成后恢复无需重新提交管理员凭据（按持久化的
//! `admin_user_id` 绑定角色，见 `admin_steps`）；S02 未完成则要求凭据。
//! COMMIT 结果不明确时 Step 不会被标记完成——下一次恢复按 Check-first
//! 幂等语义重新检查实际对象（对象已存在且属性一致 = 恢复成功）。

pub mod admin_steps;
pub mod executor;
pub mod steps;
pub mod token_steps;

use chrono::Utc;

use crate::dto::{BootstrapRequest, BootstrapResponse, BootstrapStatusResponse, BootstrapStepView};
use crate::error::IamError;
use crate::state::AppState;

use admin_steps::{AdminCredentials, StepFailure};
use steps::{StepsState, ALL_STEP_KEYS};

/// Bootstrap 密码专用 Header（设计 3.2：只允许 Bootstrap API 使用，不进
/// 日志、不持久化、不进入普通 API 默认 Header）。
pub const INIT_PASSWORD_HEADER: &str = "X-LMMS-Init-Password";

/// 读取 `LMMS_INIT_PASSWORD`（每次请求直读 env：未配置 → Bootstrap 404）。
pub fn init_password() -> Option<String> {
    std::env::var("LMMS_INIT_PASSWORD")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 常量时间比较（防时序侧信道；不引入新依赖）。
fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub struct BootstrapService {
    state: AppState,
    /// 测试注入的密码覆盖（None = 读 env `LMMS_INIT_PASSWORD`）。
    init_password_override: Option<Option<String>>,
    /// 测试注入的 token-service 地址（None = 读 env `TOKEN_SERVICE_URL`）。
    token_service_url_override: Option<String>,
}

impl BootstrapService {
    pub fn new(state: AppState) -> Self {
        Self {
            state,
            init_password_override: None,
            token_service_url_override: None,
        }
    }

    /// 测试专用：显式注入 init password（`None` = 模拟未配置）。
    pub fn with_init_password(state: AppState, password: Option<&str>) -> Self {
        Self {
            state,
            init_password_override: Some(password.map(str::to_string)),
            token_service_url_override: None,
        }
    }

    /// 测试专用：注入 token-service 地址（默认读 env `TOKEN_SERVICE_URL`，
    /// 与 main.rs 组装 TokenForwardClient 的来源一致）。
    pub fn with_token_service_url(mut self, url: String) -> Self {
        self.token_service_url_override = Some(url);
        self
    }

    fn effective_password(&self) -> Option<String> {
        match &self.init_password_override {
            Some(pw) => pw.clone(),
            None => init_password(),
        }
    }

    fn effective_token_service_url(&self) -> String {
        self.token_service_url_override.clone().unwrap_or_else(|| {
            std::env::var("TOKEN_SERVICE_URL")
                .unwrap_or_else(|_| "http://token-service:8082".into())
        })
    }

    // ── GET /v1/bootstrap/status ────────────────────────────────────────

    pub async fn status(
        &self,
        password_header: Option<String>,
    ) -> Result<BootstrapStatusResponse, IamError> {
        // 1. 未配置密码 → 404（不查库、不泄漏功能存在性）。
        let expected = self
            .effective_password()
            .ok_or(IamError::BootstrapDisabled)?;

        // 2. 读取初始化记录（不存在 / 已完成 → 404，密码校验之前）。
        let record = executor::fetch_latest_request(&self.state.db)
            .await
            .map_err(db_err)?;
        if let Some(record) = &record {
            if record.status == "completed" {
                return Err(IamError::BootstrapCompleted);
            }
        }

        // 3. 密码校验（配置了就必须携带且正确）。
        verify_password(password_header, &expected)?;

        // 4. 组装状态视图。
        let (overall, steps) = match &record {
            None => ("pending".to_string(), Vec::new()),
            Some(r) => {
                let s = StepsState::parse(r.steps.as_ref());
                let overall = match r.status.as_str() {
                    "failed" => "failed",
                    _ => "initializing",
                };
                (overall.to_string(), step_views(&s))
            }
        };
        Ok(BootstrapStatusResponse {
            status: overall,
            steps,
        })
    }

    // ── POST /v1/bootstrap ──────────────────────────────────────────────

    pub async fn bootstrap(
        &self,
        req: BootstrapRequest,
        password_header: Option<String>,
    ) -> Result<BootstrapResponse, IamError> {
        // 1. 未配置密码 → 404。
        let expected = self
            .effective_password()
            .ok_or(IamError::BootstrapDisabled)?;

        // 2. 密码校验（错误 → 403，不创建初始化记录）。
        verify_password(password_header, &expected)?;

        // 3. 定位 / 创建初始化记录（单实例语义：至多一条活动记录）。
        //    - completed → 404（Bootstrap 永久关闭）。
        //    - running/failed → 恢复（跳过已完成步骤）。
        //    - 不存在 → 创建新记录。
        let existing = executor::fetch_latest_request(&self.state.db)
            .await
            .map_err(db_err)?;
        let (request_id, steps) = match existing {
            Some(r) if r.status == "completed" => return Err(IamError::BootstrapCompleted),
            Some(r) => (r.id, StepsState::parse(r.steps.as_ref())),
            None => {
                let id = executor::create_request(&self.state.db)
                    .await
                    .map_err(db_err)?;
                (id, StepsState::initial())
            }
        };

        // 4. 凭据需求判定：首管理员 Step 未完成 → 必须重新提交凭据
        //    （绝不持久化明文密码）。
        let creds = if admin_steps::credentials_needed(steps.first_admin_completed()) {
            AdminCredentials::from_request(&req)?
        } else {
            None
        };

        // 5. 顺序执行全部未完成步骤。
        self.run_steps(request_id, steps, creds.as_ref()).await
    }

    // ── 内部：步骤执行循环 ──────────────────────────────────────────────

    async fn run_steps(
        &self,
        request_id: i64,
        mut steps: StepsState,
        creds: Option<&AdminCredentials>,
    ) -> Result<BootstrapResponse, IamError> {
        for key in ALL_STEP_KEYS {
            if steps.get(key).status == steps::StepStatus::Completed {
                continue; // 已完成步骤跳过（幂等恢复）。
            }

            steps.set_running(key);
            self.persist(request_id, &steps).await?;

            let outcome = self.run_single_step(key, request_id, creds).await;
            match outcome {
                Ok(()) => {
                    steps.set_completed(key);
                    self.persist(request_id, &steps).await?;
                }
                Err(StepFailure::Timeout) => {
                    // 数据库原生锁等待/语句超时：可重试——不写 failed/
                    // last_error（事务已回滚、状态未污染），返回 409 让
                    // 用户再次触发恢复。
                    tracing::warn!(
                        step = %key,
                        request_id,
                        "bootstrap step timed out on database lock/statement; returning retryable conflict"
                    );
                    return Err(IamError::BootstrapConflict(
                        "bootstrap database lock wait timeout; retry recovery".into(),
                    ));
                }
                Err(failure) => {
                    let (summary, err) = map_failure(key, &failure);
                    steps.set_failed(key, summary);
                    // P2-02：failed 状态持久化错误不得静默忽略——持久化
                    // 成功才返回原业务错误；持久化失败（或未命中恰一行）
                    // 记 error 日志并返回反映持久化失败的内部错误，绝不
                    // 伪装成普通业务失败。
                    return Err(persist_step_failure(
                        &self.state.db,
                        request_id,
                        key,
                        &steps.to_value(),
                        summary,
                        err,
                    )
                    .await);
                }
            }
        }

        if !steps.all_completed() {
            return Err(IamError::Internal(
                "bootstrap steps incomplete after execution loop".into(),
            ));
        }
        // 唯一完成入口：全部 Step 完成 → 总状态 completed（此后 404）。
        // P2-02：完成标记必须恰命中一行，0 行 = 完成状态未持久化。
        finalize_completion(&self.state.db, request_id, &steps.to_value(), Utc::now()).await?;

        let admin_username = self.admin_username_for_response(creds, request_id).await;
        Ok(BootstrapResponse {
            status: "completed".to_string(),
            admin_username,
            steps: step_views(&steps),
        })
    }

    async fn persist(&self, request_id: i64, steps: &StepsState) -> Result<(), IamError> {
        persist_step_state(&self.state.db, request_id, &steps.to_value(), Utc::now()).await
    }

    async fn run_single_step(
        &self,
        key: &str,
        request_id: i64,
        creds: Option<&AdminCredentials>,
    ) -> Result<(), StepFailure> {
        match key {
            steps::STEP_DEFAULT_TENANT => admin_steps::run_default_tenant(&self.state.db).await,
            steps::STEP_FIRST_ADMIN_USER => {
                let Some(creds) = creds else {
                    // S02 未完成但本请求未携带凭据（HTTP 层已校验，防御）。
                    return Err(StepFailure::Failed("admin credentials required"));
                };
                admin_steps::run_first_admin_user(&self.state, request_id, creds)
                    .await
                    .map(|_| ())
            }
            steps::STEP_ADMIN_PLATFORM_ROLE | steps::STEP_ADMIN_TENANT_ROLE => {
                // 无凭据恢复：绑定目标 = 持久化的 admin_user_id。
                if key == steps::STEP_ADMIN_PLATFORM_ROLE {
                    admin_steps::run_admin_platform_role(&self.state, request_id).await
                } else {
                    admin_steps::run_admin_tenant_role(&self.state, request_id).await
                }
            }
            steps::STEP_INTERNAL_IDENTITIES
            | steps::STEP_GRANT_IAM_TO_TOKEN
            | steps::STEP_GRANT_NTF_TO_IAM => {
                let provisioner = self.provisioner();
                match key {
                    steps::STEP_INTERNAL_IDENTITIES => {
                        token_steps::run_internal_identities(&provisioner).await
                    }
                    steps::STEP_GRANT_IAM_TO_TOKEN => {
                        token_steps::run_grant_iam_to_token(&provisioner).await
                    }
                    _ => token_steps::run_grant_ntf_to_iam(&provisioner).await,
                }
            }
            other => Err(StepFailure::Failed(unknown_step(other))),
        }
    }

    /// 响应中的首管理员用户名（优先本次凭据；无凭据恢复时按认领 id 反查）。
    async fn admin_username_for_response(
        &self,
        creds: Option<&AdminCredentials>,
        request_id: i64,
    ) -> Option<String> {
        if let Some(c) = creds {
            return Some(c.username.clone());
        }
        let user_id = executor::claimed_admin_user_id(&self.state.db, request_id)
            .await
            .ok()??;
        let row: Option<(String,)> = idevance_common_db::db_fetch_optional!(
            self.state.db,
            (String,),
            "SELECT username FROM iam_users WHERE id = ? AND deleted_at IS NULL",
            &user_id
        )
        .ok()?;
        row.map(|(u,)| u)
    }

    fn provisioner(&self) -> token_steps::BootstrapProvisioner {
        token_steps::BootstrapProvisioner::new(
            self.state.service_jwt.clone(),
            self.effective_token_service_url(),
        )
    }
}

fn unknown_step(key: &str) -> &'static str {
    tracing::error!(step = %key, "bootstrap unknown step key");
    "unknown step"
}

/// 回查初始化记录的实际状态，给 0 行更新一个可定位的原因（P2-02）。
/// 回查自身失败时不掩盖原始问题，报告"原因未知"。
async fn describe_record(pool: &idevance_common_db::DbPool, request_id: i64) -> String {
    match executor::fetch_request(pool, request_id).await {
        Ok(None) => "request record does not exist".to_string(),
        Ok(Some(r)) => format!("request record status = {}", r.status),
        Err(e) => format!("cause unknown (cause lookup failed: {e})"),
    }
}

/// 持久化行数核对：UPDATE 必须恰命中 1 行，否则报 Internal（P2-02）。
///
/// 当前状态机下不存在"0 行的正常幂等场景"：记录总在执行前创建，且每次
/// 持久化都伴随 steps 状态推进与 updated_at 变化（MySQL 的受影响行数在
/// "值未变"时为 0）。0 行一律异常——回查只为给出可定位的原因，不改变判定。
async fn require_one_row(
    pool: &idevance_common_db::DbPool,
    stage: &'static str,
    request_id: i64,
    rows: u64,
) -> Result<(), IamError> {
    if rows == 1 {
        return Ok(());
    }
    let cause = describe_record(pool, request_id).await;
    tracing::error!(
        stage,
        request_id,
        rows,
        cause = %cause,
        "bootstrap persist touched unexpected row count"
    );
    Err(IamError::Internal(format!(
        "bootstrap {stage} affected {rows} rows, not 1 (request {request_id}: {cause})"
    )))
}

/// 持久化步骤状态，必须恰命中 1 行（P2-02：0 行绝不视为持久化成功）。
pub async fn persist_step_state(
    pool: &idevance_common_db::DbPool,
    request_id: i64,
    steps_value: &serde_json::Value,
    now: chrono::DateTime<Utc>,
) -> Result<(), IamError> {
    let n = executor::persist_step_progress(pool, request_id, steps_value, now)
        .await
        .map_err(|e| map_db_err("step persist", e))?;
    require_one_row(pool, "step persist", request_id, n).await
}

/// 完成标记，必须恰命中 1 行（P2-02：0 行绝不视为完成成功）。
pub async fn finalize_completion(
    pool: &idevance_common_db::DbPool,
    request_id: i64,
    steps_value: &serde_json::Value,
    now: chrono::DateTime<Utc>,
) -> Result<(), IamError> {
    let n = executor::mark_completed(pool, request_id, steps_value, now)
        .await
        .map_err(db_err)?;
    require_one_row(pool, "completion persist", request_id, n).await
}

/// 持久化步骤失败状态并返回应向上抛出的错误（P2-02）。
///
/// - 持久化成功（恰 1 行）→ 返回原业务错误 [`IamError`]；
/// - 持久化失败（DB 错误 / 未命中恰 1 行）→ 记 error 日志（request_id、
///   step key、持久化错误；不含凭据），返回反映**状态持久化失败**的
///   内部错误——绝不静默吞掉、也不伪装成普通业务失败。
///
/// 独立成函数以便故障注入测试直接驱动（RENAME 表 → 断言内部错误）。
pub async fn persist_step_failure(
    pool: &idevance_common_db::DbPool,
    request_id: i64,
    step_key: &str,
    steps_value: &serde_json::Value,
    summary: &str,
    business_err: IamError,
) -> IamError {
    match executor::mark_step_failed(pool, request_id, steps_value, summary, Utc::now()).await {
        Ok(1) => business_err,
        Ok(n) => {
            let cause = describe_record(pool, request_id).await;
            tracing::error!(
                request_id,
                step = %step_key,
                failure_summary = %summary,
                rows = n,
                cause = %cause,
                "bootstrap failed-state persist touched unexpected row count"
            );
            IamError::Internal(format!(
                "bootstrap failed-state persist affected {n} rows (request {request_id}, step {step_key}: {cause})"
            ))
        }
        Err(e) => {
            // 日志带原始失败摘要（静态错误码，不含凭据）：此刻库里该步骤
            // 仍是 running、没有 last_error，日志是唯一的失败原因来源。
            tracing::error!(
                request_id,
                step = %step_key,
                failure_summary = %summary,
                persist_error = %e,
                "bootstrap failed-state persist failed; surfacing persist error"
            );
            IamError::Internal(format!(
                "bootstrap failed-state persist failed (request {request_id}, step {step_key}, failure {summary}): {e}"
            ))
        }
    }
}

fn step_status_str(s: &steps::StepStatus) -> &'static str {
    match s {
        steps::StepStatus::Pending => "pending",
        steps::StepStatus::Running => "running",
        steps::StepStatus::Completed => "completed",
        steps::StepStatus::Failed => "failed",
    }
}

fn step_views(steps: &StepsState) -> Vec<BootstrapStepView> {
    steps
        .steps
        .iter()
        .map(|s| BootstrapStepView {
            key: s.key.clone(),
            status: step_status_str(&s.status).to_string(),
            attempts: s.attempts,
        })
        .collect()
}

fn verify_password(header: Option<String>, expected: &str) -> Result<(), IamError> {
    match header {
        Some(provided) if constant_time_eq(&provided, expected) => Ok(()),
        _ => Err(IamError::BootstrapPasswordMismatch),
    }
}

fn map_failure(key: &str, failure: &StepFailure) -> (&'static str, IamError) {
    match failure {
        StepFailure::Conflict(msg) => ("step_conflict", IamError::BootstrapConflict(msg.clone())),
        StepFailure::Failed(code) => (
            code,
            IamError::BootstrapStepFailed(format!("step {key} failed")),
        ),
        StepFailure::Dependency(_) => (
            "dependency_unavailable",
            IamError::BootstrapDependencyUnavailable,
        ),
        StepFailure::Timeout => (
            "db_lock_timeout",
            IamError::BootstrapConflict(
                "bootstrap database lock wait timeout; retry recovery".into(),
            ),
        ),
    }
}

fn db_err(e: idevance_common_db::sqlx::Error) -> IamError {
    if executor::is_lock_or_statement_timeout(&e) {
        IamError::BootstrapConflict("bootstrap database lock wait timeout; retry recovery".into())
    } else {
        IamError::Internal(format!("bootstrap db error: {e}"))
    }
}

/// Bootstrap 数据库错误统一映射（SIMPLIFY）：数据库原生锁等待/语句超时
/// → 可重试 409；其余 → 500。
pub(crate) fn map_db_err(context: &'static str, e: idevance_common_db::sqlx::Error) -> IamError {
    if executor::is_lock_or_statement_timeout(&e) {
        tracing::warn!(
            stage = context,
            "bootstrap database timeout; returning retryable conflict"
        );
        IamError::BootstrapConflict("bootstrap database lock wait timeout; retry recovery".into())
    } else {
        tracing::error!(stage = context, error = %e, "bootstrap database error");
        IamError::Internal(format!("bootstrap {context} failed: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_eq_basic() {
        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abc", "abd"));
        assert!(!constant_time_eq("abc", "abcd"));
        assert!(!constant_time_eq("", "a"));
        assert!(constant_time_eq("", ""));
    }

    #[test]
    fn init_password_missing_when_env_unset() {
        // CI / 测试环境默认未设置（不能依赖进程 env 的现状断言 Some）。
        // 只验证函数不 panic；具体 env 注入断言放在集成测试。
        let _ = init_password();
    }

    #[test]
    fn verify_password_rejects_missing_header() {
        assert!(verify_password(None, "secret").is_err());
        assert!(verify_password(Some("wrong".into()), "secret").is_err());
        assert!(verify_password(Some("secret".into()), "secret").is_ok());
    }
}
