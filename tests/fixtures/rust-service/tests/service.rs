use rust_service::api::{find, register};
use rust_service::service::{OrderService, UserService};

#[test]
fn users_are_numbered() {
    let mut users = UserService::default();
    assert_eq!(users.create("Анна"), "Пользователь 🚀 Анна #1");
    assert_eq!(register(&mut users, "Bob"), "Пользователь 🚀 Bob #2");
    assert_eq!(find(&users, 2), "user 2");
}

#[test]
fn orders_are_numbered() {
    let mut orders = OrderService::default();
    assert_eq!(orders.create(), 1);
    assert_eq!(find(&orders, 2), "none");
}
