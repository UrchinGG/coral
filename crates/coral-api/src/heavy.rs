use std::time::Duration;

use tokio::sync::{Semaphore, SemaphorePermit};

use crate::error::ApiError;

const CONCURRENT_RECONSTRUCTIONS: usize = 8;
const QUEUE_TIMEOUT: Duration = Duration::from_secs(10);

static RECONSTRUCTIONS: Semaphore = Semaphore::const_new(CONCURRENT_RECONSTRUCTIONS);

pub async fn reconstruction_permit() -> Result<SemaphorePermit<'static>, ApiError> {
    tokio::time::timeout(QUEUE_TIMEOUT, RECONSTRUCTIONS.acquire())
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| {
            ApiError::ServiceUnavailable(
                "too many history requests in progress; retry shortly".into(),
            )
        })
}
