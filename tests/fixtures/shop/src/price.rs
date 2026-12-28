use crate::stock::Stock;

pub trait Priced {
    /// In cents.
    fn price(&self) -> u32;

    fn is_free(&self) -> bool {
        self.price() == 0
    }
}

/// Defined in another file than the type.
impl Priced for Stock {
    fn price(&self) -> u32 {
        self.len() as u32
    }
}

pub fn total(all: &[&dyn Priced]) -> u32 {
    all.iter().map(|one| one.price()).sum()
}
