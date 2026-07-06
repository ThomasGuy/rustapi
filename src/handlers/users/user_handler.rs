use axum::{extract::State, http::StatusCode, Json};
use diesel::prelude::*;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::CurrentUser;
use crate::database::{get_connection, AppJson, AppResult, AppState, DbConnection, DbError};
use crate::models::users::{NewUser, User};
use crate::schema::users;
use crate::utils::hash_password;

#[derive(Debug, Deserialize)]
pub struct UserSignIn {
    username: String,
    email: String,
    password: String,
}

// POST /user/signup
#[tracing::instrument(skip(state, payload), fields(user.email = %payload.email))]
pub async fn register(
    State(state): State<AppState>,
    AppJson(payload): AppJson<UserSignIn>,
) -> AppResult<(StatusCode, Json<User>)> {
    let mut conn: DbConnection = get_connection(&state.pool).await?;
    let hashed = hash_password(&payload.password)?;

    let new_user = NewUser {
        username: payload.username,
        email: payload.email,
        password_hash: hashed,
        is_admin: false,
    };

    let user = diesel::insert_into(users::table)
        .values(&new_user)
        .get_result::<User>(&mut conn)
        .map_err(DbError::from)?;

    // 3. Tracing automatically includes user.email from the instrument macro
    tracing::info!(user_id = %user.id, "Successfully created user");

    Ok((StatusCode::CREATED, Json(user)))
}

// GET /user
pub async fn all_users(
    State(state): State<AppState>,
    CurrentUser(_user): CurrentUser,
) -> AppResult<Json<Vec<User>>> {
    let users_list = tokio::task::spawn_blocking(move || -> Result<Vec<User>, DbError> {
        let mut conn: DbConnection = state.pool.get().map_err(DbError::PoolError)?;
        users::table
            .load::<User>(&mut conn)
            .map_err(DbError::DatabaseError)
    })
    .await
    .map_err(DbError::from)??;

    Ok(Json(users_list))
}

// GET /user/check
pub async fn user_check(CurrentUser(_user): CurrentUser) -> (StatusCode, Json<Value>) {
    (
        StatusCode::OK,
        Json(json!({
            "status": "ok",
            "version": env!("CARGO_PKG_VERSION"),
        })),
    )
}
