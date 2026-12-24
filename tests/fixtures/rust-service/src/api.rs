use crate::service::{Repository, UserService};

pub fn register(service: &mut UserService, name: &str) -> String {
    service.create(name)
}

pub fn find(repository: &dyn Repository, id: u32) -> String {
    repository.load(id).unwrap_or_else(|| "none".to_owned())
}
