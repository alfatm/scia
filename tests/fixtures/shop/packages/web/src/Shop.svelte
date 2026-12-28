<script lang="ts">
  import { Orders } from "../../api/src/orders";
  const orders = new Orders();
  let count = $state(orders.place("я"));
  function again(name: string) {
    count = orders.place(name);
  }
</script>

<button onclick={() => again("x")}>{count} {orders.last}</button>
<button onclick={() => orders.place("markup")}>one more</button>
