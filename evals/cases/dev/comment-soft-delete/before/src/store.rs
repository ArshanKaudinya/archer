use std::collections::HashMap;

pub struct User {
    pub id: u64,
    pub is_moderator: bool,
}

pub struct Comment {
    pub id: u64,
    pub author_id: u64,
    pub body: String,
}

#[derive(Default)]
pub struct Store {
    comments: HashMap<u64, Comment>,
}

impl Store {
    pub fn insert(&mut self, comment: Comment) {
        self.comments.insert(comment.id, comment);
    }

    pub fn comment(&self, id: u64) -> Option<&Comment> {
        self.comments.get(&id)
    }

    pub fn remove(&mut self, id: u64) {
        self.comments.remove(&id);
    }
}
