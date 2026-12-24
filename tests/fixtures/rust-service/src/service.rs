/// Creates users 🦀 and remembers how many there are.
#[derive(Debug, Default)]
pub struct UserService {
    created: u32,
}

impl UserService {
    pub fn create(&mut self, name: &str) -> String {
        self.created += 1;
        labelled("Пользователь 🚀", name, self.created)
    }
}

#[derive(Debug, Default)]
pub struct OrderService {
    created: u32,
}

impl OrderService {
    pub fn create(&mut self) -> u32 {
        self.created += 1;
        self.created
    }
}

pub trait Repository {
    fn load(&self, id: u32) -> Option<String>;
}

impl Repository for UserService {
    fn load(&self, id: u32) -> Option<String> {
        (id <= self.created).then(|| format!("user {id}"))
    }
}

impl Repository for OrderService {
    fn load(&self, id: u32) -> Option<String> {
        (id <= self.created).then(|| format!("order {id}"))
    }
}

fn labelled(label: &str, name: &str, number: u32) -> String {
    format!("{label} {name} #{number}")
}

#[allow(dead_code)]
fn never_called() -> u32 {
    42
}
