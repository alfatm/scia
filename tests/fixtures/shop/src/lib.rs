//! A shop whose stock and whose basket both have a method `add`.

pub mod basket;
pub mod price;
pub mod stock;

use basket::Basket;
use stock::Stock;

/// Moves goods into the basket, and what is left over back to the stock.
pub fn buy(stock: &mut Stock, basket: &mut Basket, name: &str, count: u32) -> u32 {
    let taken = stock.take(name, count);
    basket.add(name, taken);
    if taken < count {
        stock.add(name, 0);
    }
    taken
}

/// Sends a whole order back.
pub fn cancel(stock: &mut Stock, basket: Basket) {
    for (name, count) in basket.goods {
        stock.add(&name, count);
    }
}

#[cfg(feature = "late")]
pub fn restock(stock: &mut Stock) {
    stock.add("late", 1);
}

#[macro_export]
macro_rules! fill {
    ($stock:expr, $name:expr) => {
        $stock.add($name, 100)
    };
}
