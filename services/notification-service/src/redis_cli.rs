use redis::aio::ConnectionManager;

/// Redis 连接封装。未读数缓存已移除（unread_count 以数据库为权威来源，
/// 见 `db::unread_count_db` 与 `rest::unread_count`），当前仅剩限流
/// （`RateLimiter`）在用；保留薄封装以复用连接管理。
#[derive(Clone)]
pub struct RedisCli {
    pub conn: ConnectionManager,
}

impl RedisCli {
    pub async fn connect(url: &str) -> anyhow::Result<Self> {
        let client = redis::Client::open(url)?;
        let conn = ConnectionManager::new(client).await?;
        Ok(Self { conn })
    }
}
