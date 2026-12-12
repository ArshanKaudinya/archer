use crate::api::{with_retries, ApiError, Method, Transport};

pub struct Servers<'a> {
    pub transport: &'a dyn Transport,
}

impl Servers<'_> {
    pub fn status(&self, id: &str) -> Result<String, ApiError> {
        let path = format!("/v1/servers/{id}");
        with_retries(4, || self.transport.send(Method::Get, &path, &[]))
    }

    pub fn create(&self, name: &str, size: &str) -> Result<String, ApiError> {
        let form = [("name", name), ("size", size)];
        with_retries(4, || {
            self.transport.send(Method::Post, "/v1/servers", &form)
        })
    }
}
