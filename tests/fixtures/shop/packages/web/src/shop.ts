import { Orders, label } from "../../api/src/orders";

export const orders = new Orders();
export const placed = orders.place("web");
export const title = label({ name: "web" });
