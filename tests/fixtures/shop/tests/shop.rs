use shop::basket::Basket;
use shop::price::{Priced, total};
use shop::stock::Stock;
use shop::{buy, cancel};

#[test]
fn what_is_bought_leaves_the_stock() {
    let (mut stock, mut basket) = (Stock::default(), Basket::default());
    stock.add("чай", 2);
    shop::fill!(stock, "tea");
    assert_eq!(buy(&mut stock, &mut basket, "чай", 3), 2);
    assert!(!basket.is_free(), "Stock::add was not called");
    assert_eq!(total(&[&stock, &basket]), 22);
    cancel(&mut stock, basket);
}
