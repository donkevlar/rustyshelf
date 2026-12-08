use rustyshelf_auth::TokenManager;
use rustyshelf_db::Database;
use serde_json::{json, Value};
use socketioxide::extract::{Data, SocketRef};
pub use socketioxide::layer::SocketIoLayer;
use socketioxide::SocketIo;
use tracing::{debug, warn};

/// Permission-scoped Socket.IO v4 authority mirroring Audiobookshelf's `SocketAuthority`.
#[derive(Clone)]
pub struct SocketAuthority {
    io: SocketIo,
}

impl SocketAuthority {
    /// Build a `socketioxide` Tower layer + `SocketAuthority` emitter handle.
    pub fn build(db: Database, tokens: TokenManager) -> (SocketIoLayer, Self) {
        let (layer, io) = SocketIo::new_layer();

        let db_for_ns = db.clone();
        let tokens_for_ns = tokens.clone();

        io.ns("/", move |socket: SocketRef| {
            let db = db_for_ns.clone();
            let tokens = tokens_for_ns.clone();
            async move {
                debug!(sid = %socket.id, "Socket.IO client connected");

                socket.on("auth", move |s: SocketRef, Data::<String>(token)| {
                    let db = db.clone();
                    let tokens = tokens.clone();
                    async move {
                        let user_opt = if let Ok(claims) = tokens.validate_access_token(&token) {
                            db.find_user_by_id(&claims.user_id).await.ok().flatten()
                        } else {
                            db.find_user_by_api_key(&token).await.ok().flatten()
                        };

                        let Some(user) = user_opt else {
                            warn!(sid = %s.id, "Socket.IO auth rejected: invalid token");
                            let _ = s.emit("auth_failed", &json!({}));
                            let _ = s.emit("invalid_token", &json!({}));
                            return;
                        };
                        if !user.is_active || user.is_locked {
                            let _ = s.emit("auth_failed", &json!({}));
                            let _ = s.emit("invalid_token", &json!({}));
                            return;
                        }

                        let user_room = format!("user:{}", user.id);
                        s.join(user_room);
                        s.join("authenticated");
                        if user.is_admin_or_up() {
                            s.join("admins");
                        }

                        let progress = db
                            .get_user_media_progress(&user.id)
                            .await
                            .unwrap_or_default();
                        let _ = s.emit(
                            "init",
                            &json!({
                                "user": user.to_browser_json(progress),
                                "userId": user.id
                            }),
                        );
                    }
                });

                socket.on("set_log_listener", move |s: SocketRef| async move {
                    s.join("log_listeners");
                });

                socket.on("remove_log_listener", move |s: SocketRef| async move {
                    s.leave("log_listeners");
                });
            }
        });

        (layer, Self { io })
    }

    /// Emit an event to a specific user's connected clients (`SocketAuthority.clientEmitter`).
    pub fn client_emitter(&self, user_id: &str, event: &str, payload: &Value) {
        let io = self.io.clone();
        let room = format!("user:{user_id}");
        let ev = event.to_string();
        let data = payload.clone();
        tokio::spawn(async move {
            let _ = io.to(room).emit(ev, &data).await;
        });
    }

    /// Emit an event to connected admin/root clients (`SocketAuthority.adminEmitter`).
    pub fn admin_emitter(&self, event: &str, payload: &Value) {
        let io = self.io.clone();
        let ev = event.to_string();
        let data = payload.clone();
        tokio::spawn(async move {
            let _ = io.to("admins").emit(ev, &data).await;
        });
    }

    /// Broadcast an event to all authenticated clients (`SocketAuthority.emitter`).
    pub fn emitter(&self, event: &str, payload: &Value) {
        let io = self.io.clone();
        let ev = event.to_string();
        let data = payload.clone();
        tokio::spawn(async move {
            let _ = io.to("authenticated").emit(ev, &data).await;
        });
    }

    /// Broadcast a structured log entry to connected `/config/logs` viewers.
    pub fn log_emitter(&self, entry: &Value) {
        let io = self.io.clone();
        let data = entry.clone();
        tokio::spawn(async move {
            let _ = io.to("log_listeners").emit("log", &data).await;
        });
    }
}
