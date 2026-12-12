use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Delete,
}

#[derive(Debug)]
pub enum ApiError {
    Timeout,
    Status(u16),
    Decode(String),
}

pub trait Transport {
    fn send(&self, method: Method, path: &str, form: &[(&str, &str)]) -> Result<String, ApiError>;
}

pub fn with_retries<T>(
    attempts: u32,
    mut call: impl FnMut() -> Result<T, ApiError>,
) -> Result<T, ApiError> {
    let mut attempt = 1;
    loop {
        match call() {
            Err(ApiError::Timeout | ApiError::Status(500..=599)) if attempt < attempts => {
                std::thread::sleep(Duration::from_millis(200 << attempt));
                attempt += 1;
            }
            result => return result,
        }
    }
}
