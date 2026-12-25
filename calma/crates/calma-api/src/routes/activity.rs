//! Who is responsible for a process and what happened to it (`Spec 01B`).

use std::collections::HashMap;

use calma_store::{UserRepo, UserRole};
use serde::Serialize;

use crate::middleware::validation;
use crate::state::AppState;
use crate::{ApiFailure, ApiResult};

/// The longest description of a process, in characters (`FR-1`).
const MAX_DESCRIPTION_CHARS: usize = 2_000;

/// A user as shown to other users: never an email address.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UserRef {
    pub id: String,
    pub name: String,
    pub disabled: bool,
}

/// Resolve user IDs to their names, once per user.
pub(crate) async fn user_refs(
    state: &AppState,
    ids: Vec<&str>,
) -> ApiResult<HashMap<String, UserRef>> {
    let mut refs = HashMap::new();
    for id in ids {
        if refs.contains_key(id) {
            continue;
        }
        let user = state
            .store()
            .get_user_by_id(id)
            .await
            .map_err(ApiFailure::from)?;
        if let Some(user) = user {
            refs.insert(
                id.to_string(),
                UserRef {
                    id: user.id,
                    name: user.name,
                    disabled: user.disabled,
                },
            );
        }
    }
    Ok(refs)
}

/// Resolve the owner of one process.
pub(crate) async fn owner_ref(state: &AppState, id: &str) -> ApiResult<UserRef> {
    let refs = user_refs(state, vec![id]).await?;
    Ok(find_owner(&refs, id))
}

/// The owner is a foreign key, so it always resolves; an ID is the fallback.
pub(crate) fn find_owner(refs: &HashMap<String, UserRef>, id: &str) -> UserRef {
    refs.get(id).cloned().unwrap_or_else(|| UserRef {
        id: id.to_string(),
        name: id.to_string(),
        disabled: false,
    })
}

/// Check the description and a new owner of a process (`FR-1`).
///
/// `current_owner` is not checked again, so that a form which sends every field
/// still works after the owner was disabled (`EC-2`).
pub(crate) async fn validate_docs(
    state: &AppState,
    description: &str,
    owner_id: &str,
    current_owner: &str,
) -> ApiResult<()> {
    if description.chars().count() > MAX_DESCRIPTION_CHARS {
        return Err(validation(format!(
            "description must not be longer than {MAX_DESCRIPTION_CHARS} characters"
        )));
    }
    if owner_id == current_owner {
        return Ok(());
    }
    let owner = state
        .store()
        .get_user_by_id(owner_id)
        .await
        .map_err(ApiFailure::from)?;
    match owner {
        Some(user) if !user.disabled && user.role != UserRole::Viewer => Ok(()),
        _ => Err(validation(
            "ownerId must be an enabled user with the admin or editor role",
        )),
    }
}
