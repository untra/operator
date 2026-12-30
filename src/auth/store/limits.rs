use super::*;

impl AuthStore {
    /// Check a rate-limit bucket without recording an attempt.
    pub fn check_rate_limit(&self, bucket: &str) -> Result<RateLimitDecision> {
        let now = Utc::now();
        self.with_conn(|conn| {
            let retry_after: Option<Option<String>> = conn
                .query_row(
                    "SELECT retry_after FROM rate_limit WHERE bucket = ?1",
                    [bucket],
                    |r| r.get(0),
                )
                .optional()?;

            let Some(Some(retry_after)) = retry_after else {
                return Ok(RateLimitDecision::Allow);
            };
            let retry_at = parse_time(&retry_after)?;
            if retry_at <= now {
                return Ok(RateLimitDecision::Allow);
            }
            Ok(RateLimitDecision::Backoff {
                retry_after_secs: (retry_at - now).num_seconds().max(1) as u64,
            })
        })
    }

    /// Record a failed attempt and extend the backoff.
    ///
    /// Delay grows exponentially and is capped. It never becomes a permanent
    /// lockout: on a single-account system that would be a denial-of-service
    /// against the only person who could undo it.
    pub fn record_failure(&self, bucket: &str) -> Result<()> {
        const MAX_BACKOFF_SECS: i64 = 15 * 60;
        let now = Utc::now();

        self.with_conn(|conn| {
            let attempts: Option<i64> = conn
                .query_row(
                    "SELECT attempts FROM rate_limit WHERE bucket = ?1",
                    [bucket],
                    |r| r.get(0),
                )
                .optional()?;

            let attempts = attempts.unwrap_or(0) + 1;
            // No delay for the first few attempts, then 2^n seconds, capped.
            let delay = if attempts <= 3 {
                0
            } else {
                (1i64 << (attempts - 3).min(20)).min(MAX_BACKOFF_SECS)
            };
            let retry_after = (now + Duration::seconds(delay)).to_rfc3339();

            conn.execute(
                "INSERT INTO rate_limit (bucket, attempts, first_at, last_at, retry_after) \
                 VALUES (?1, ?2, ?3, ?3, ?4) \
                 ON CONFLICT(bucket) DO UPDATE SET \
                   attempts = ?2, last_at = ?3, retry_after = ?4",
                rusqlite::params![bucket, attempts, now.to_rfc3339(), retry_after],
            )?;
            Ok(())
        })
    }

    /// Clear a bucket after a success.
    pub fn clear_rate_limit(&self, bucket: &str) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute("DELETE FROM rate_limit WHERE bucket = ?1", [bucket])?;
            Ok(())
        })
    }
}
