use crate::store::{Store, User};

#[derive(Debug, PartialEq, Eq)]
pub enum CommentError {
    NotFound,
    Forbidden,
}

pub fn delete_comment(store: &mut Store, user: &User, comment_id: u64) -> Result<(), CommentError> {
    let comment = store.comment(comment_id).ok_or(CommentError::NotFound)?;
    if comment.author_id != user.id && !user.is_moderator {
        return Err(CommentError::Forbidden);
    }
    store.remove(comment_id);
    Ok(())
}
