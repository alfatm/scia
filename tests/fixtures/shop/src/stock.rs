use std::collections::BTreeMap;

/// What lies on the shelves 📦.
#[derive(Debug, Default)]
pub struct Stock {
    goods: BTreeMap<String, u32>,
}

impl Stock {
    /// Puts goods on the shelf.
    ///
    /// ```
    /// let mut stock = shop::stock::Stock::default();
    /// stock.add("чай", 2);
    /// ```
    pub fn add(&mut self, name: &str, count: u32) {
        *self.goods.entry(name.to_owned()).or_default() += count;
    }

    /// Takes as many as there are; `add` puts them back.
    pub fn take(&mut self, name: &str, count: u32) -> u32 {
        let there = self.goods.get_mut(name);
        let taken = there.as_ref().map_or(0, |there| count.min(**there));
        if let Some(there) = there {
            *there -= taken;
        }
        taken
    }

    pub fn len(&self) -> usize {
        self.goods.len()
    }

    #[allow(dead_code)]
    fn forgotten(&self) -> bool {
        false
    }
}
