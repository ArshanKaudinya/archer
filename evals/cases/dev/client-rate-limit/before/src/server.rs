use std::net::SocketAddr;

use crate::config::Config;

pub struct Request {
    pub peer: SocketAddr,
    pub path: String,
}

pub enum Response {
    Forward(String),
}

pub struct Server {
    config: Config,
}

impl Server {
    pub fn new(config: Config) -> Self {
        Server { config }
    }

    pub fn handle(&mut self, request: &Request) -> Response {
        Response::Forward(format!("{}{}", self.config.upstream, request.path))
    }
}
