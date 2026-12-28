use crate::price::Priced;

#[derive(Debug, Default)]
pub struct Basket {
    pub goods: Vec<(String, u32)>,
}

impl Basket {
    pub fn add(&mut self, name: &str, count: u32) {
        self.goods.push((name.to_owned(), count));
    }
}

impl Priced for Basket {
    fn price(&self) -> u32 {
        self.goods.iter().map(|(_, count)| count * 10).sum()
    }
}
