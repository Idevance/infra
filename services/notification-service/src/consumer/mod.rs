pub mod announcement_events;
pub mod iam_events;
pub mod membership;
pub mod placeholder;

use std::time::Duration;

use idevance_common_db::DbPool;
use idevance_common_event::events::{IamUserCreated, NotificationAnnouncementPublished};
use idevance_common_event::{
    span_from_envelope_trace_id, Consumer, Envelope, MySqlOutboxRepo, RabbitMqConsumer,
};
use std::sync::Arc;
use tracing::{info, warn, Instrument};

use crate::ws_hub::WsHub;

const QUEUE_NAME: &str = "notification.iam-events";
const BINDING: &str = "iam.user.created";
const ANN_BINDING: &str = "notification.announcement.published";

pub async fn run(
    pool: DbPool,
    outbox_repo: Arc<MySqlOutboxRepo>,
    event_bus_url: String,
) -> anyhow::Result<()> {
    let backoff = Duration::from_secs(5);
    loop {
        match try_subscribe(pool.clone(), outbox_repo.clone(), &event_bus_url).await {
            Ok(consumer) => {
                // Hold the consumer (and thus its durable queue + connection)
                // alive, polling connection health. Re-subscribe ONLY on an
                // actual disconnect — never on a timer — otherwise each cycle
                // would redundantly queue_declare/bind/consume on a healthy
                // broker (durable queue is idempotent, so no leak, but pure
                // churn).
                while consumer.connection().status().connected() {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
                warn!("notification consumer connection lost, resubscribing");
            }
            Err(e) => {
                warn!(error = %e, "notification consumer subscribe failed, retry in 5s");
                tokio::time::sleep(backoff).await;
            }
        }
    }
}

async fn try_subscribe(
    pool: DbPool,
    outbox_repo: Arc<MySqlOutboxRepo>,
    event_bus_url: &str,
) -> anyhow::Result<RabbitMqConsumer> {
    let consumer = RabbitMqConsumer::new(event_bus_url).await?;
    consumer
        .subscribe::<IamUserCreated, _, _>(
            QUEUE_NAME,
            &[BINDING],
            move |env: Envelope<IamUserCreated>| {
                let pool = pool.clone();
                let outbox_repo = outbox_repo.clone();
                let span = span_from_envelope_trace_id(&env, "notification.iam-events");
                async move {
                    iam_events::handle_iam_user_created(&pool, outbox_repo.as_ref(), &env).await
                }
                .instrument(span)
            },
        )
        .await?;
    info!(
        "notification consumer subscribed to {} ({})",
        QUEUE_NAME, BINDING
    );
    Ok(consumer)
}

pub async fn announcement_run(hub: WsHub, event_bus_url: String) -> anyhow::Result<()> {
    let backoff = Duration::from_secs(5);
    loop {
        match ann_try_subscribe(hub.clone(), &event_bus_url).await {
            Ok(consumer) => {
                // Hold the consumer (and thus its ephemeral queue + connection)
                // alive, polling connection health. Re-subscribe ONLY on an
                // actual disconnect — never on a timer — otherwise each cycle
                // would orphan a fresh server-named exclusive queue (the
                // auto-delete queue only disappears when its connection drops).
                while consumer.connection().status().connected() {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
                warn!("announcement consumer connection lost, resubscribing");
            }
            Err(e) => {
                warn!(error = %e, "announcement consumer subscribe failed, retry in 5s");
                tokio::time::sleep(backoff).await;
            }
        }
    }
}

async fn ann_try_subscribe(hub: WsHub, event_bus_url: &str) -> anyhow::Result<RabbitMqConsumer> {
    let consumer = RabbitMqConsumer::new(event_bus_url).await?;
    consumer
        .subscribe_ephemeral::<NotificationAnnouncementPublished, _, _>(
            &[ANN_BINDING],
            move |env: Envelope<NotificationAnnouncementPublished>| {
                let hub = hub.clone();
                let span = span_from_envelope_trace_id(&env, "notification.announcement-ws");
                async move { announcement_events::handle(&hub, &env).await }.instrument(span)
            },
        )
        .await?;
    info!(
        "announcement consumer subscribed (ephemeral) to {}",
        ANN_BINDING
    );
    Ok(consumer)
}
