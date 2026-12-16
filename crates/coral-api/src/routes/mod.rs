use axum::Router;
use axum::middleware;

use crate::{
    auth::{allow_key_or_starfish_session, require_internal_or_developer, require_moderator},
    state::AppState,
};

pub mod access;
pub mod batch;
pub mod cubelify;
pub mod guild;
pub mod hypixel;
pub mod links;
pub mod minecraft_auth;
pub mod player;
pub mod replays;
pub mod resolve;
pub mod search;
pub mod session;
pub mod starfish;
pub mod tags;
pub mod verify;
pub mod web;
pub mod winstreaks;

pub fn router(state: AppState) -> Router<AppState> {
    let public = Router::new()
        .merge(access::router())
        .merge(player::public_router())
        .merge(batch::router())
        .merge(tags::router())
        .merge(session::router())
        .merge(guild::router())
        .merge(winstreaks::router())
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            allow_key_or_starfish_session,
        ));

    let internal = Router::new()
        .merge(player::internal_router())
        .merge(hypixel::router())
        .merge(links::router())
        .merge(replays::router())
        .merge(resolve::router())
        .merge(search::router())
        .merge(verify::router())
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_internal_or_developer,
        ));

    let moderator =
        Router::new()
            .merge(tags::mod_router())
            .route_layer(middleware::from_fn_with_state(
                state.clone(),
                require_moderator,
            ));

    Router::new()
        .merge(minecraft_auth::router())
        .merge(public)
        .merge(internal)
        .merge(moderator)
        .merge(cubelify::router(state))
}
