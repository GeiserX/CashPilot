//! Whether a login still counts, for the viewers of browser desktops.

use std::sync::Arc;

use async_trait::async_trait;
use cashpilot_desktop_stream_api::{SessionCheck, SessionCheckError};
use cashpilot_server_auth::{AuthState, Principal};
use cashpilot_store_server::ServerStore;
use rusqlite::OptionalExtension;

pub(super) struct Logins {
    pub store: Arc<ServerStore>,
    pub auth: Arc<AuthState>,
}

#[async_trait]
impl SessionCheck for Logins {
    /// The cookie names the role of the day it was made. The database has today's, also after
    /// `cashpilot users` changed it from outside this process.
    async fn principal(&self, session_token: &str) -> Result<Option<Principal>, SessionCheckError> {
        let sessions = &self.auth.sessions;
        let Some(signed) = sessions.decode_token(session_token) else {
            return Ok(None);
        };
        let account: Option<(String, f64)> = self
            .store
            .with_connection(|db| {
                db.query_row(
                    "SELECT u.role,
                            MAX(COALESCE(u.password_changed_at, 0), COALESCE(r.revoked_before, 0))
                     FROM users u LEFT JOIN session_revocations r ON r.user_id = u.id
                     WHERE u.id = ?1",
                    [signed.uid],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
            })
            .map_err(|_| SessionCheckError)?;
        let Some((role, valid_from)) = account else {
            return Ok(None);
        };
        sessions.set_user_pwd_epoch(signed.uid, valid_from);
        Ok(sessions
            .decode_token(session_token)
            .filter(|now| now.role.as_str() == role))
    }
}
