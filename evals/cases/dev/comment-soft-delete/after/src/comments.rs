use crate::store::{Store, User};

#[derive(Debug, PartialEq, Eq)]
pub enum CommentError {
    NotFound,
    Forbidden,
}

pub fn delete_comment(
    store: &mut Store,
    user: &User,
    comment_id: u64,
    now: u64,
) -> Result<(), CommentError> {
    let comment = store
        .comment_mut(comment_id)
        .filter(|comment| comment.deleted_at.is_none())
        .ok_or(CommentError::NotFound)?;
    comment.deleted_at = Some(now);
    comment.deleted_by = Some(user.id);
    Ok(())
}

pub fn restore_comment(
    store: &mut Store,
    user: &User,
    comment_id: u64,
) -> Result<(), CommentError> {
    if !user.is_moderator {
        return Err(CommentError::Forbidden);
    }
    let comment = store
        .comment_mut(comment_id)
        .ok_or(CommentError::NotFound)?;
    comment.deleted_at = None;
    comment.deleted_by = None;
    Ok(())
}
