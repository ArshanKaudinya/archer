use std::net::SocketAddr;
use std::time::Instant;

use crate::config::Config;
use crate::limiter::Limiter;

pub struct Request {
    pub peer: SocketAddr,
    pub path: String,
}

pub enum Response {
    Forward(String),
    TooManyRequests,
}

pub struct Server {
    config: Config,
    limiter: Limiter,
}

impl Server {
    pub fn new(config: Config) -> Self {
        let limiter = Limiter::new(config.rate_per_second, config.burst);
        Server { config, limiter }
    }

    pub fn handle(&mut self, request: &Request, now: Instant) -> Response {
        if !self.limiter.allow(request.peer.ip(), now) {
            return Response::TooManyRequests;
        }
        Response::Forward(format!("{}{}", self.config.upstream, request.path))
    }
}
