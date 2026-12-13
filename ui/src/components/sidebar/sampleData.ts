import { api, toError } from "../../lib/api";
import { kbd } from "../../lib/platform";
import { useStore } from "../../store";

/** What the sample's first tab holds: a query over its tables, ready to run. */
export function sampleSql(): string {
  return [
    "-- The sample shop (SQLite): customers, products, orders and order_items.",
    `-- ${kbd("⌘↵")} runs the statement at the cursor; the explorer lists the tables (right-click the schema for its ER diagram).`,
    "select c.country,",
    "       count(distinct o.order_id) as orders,",
    "       round(sum(o.total_amount), 2) as revenue",
    "from orders o",
    "join customers c using (customer_id)",
    "where o.status <> 'cancelled'",
    "group by c.country",
    "order by revenue desc;",
    "",
  ].join("\n");
}

/**
 * Add the sample database as a connection (once: asked again, the same
 * one) and open a query tab on it.
 */
export async function trySampleData(): Promise<void> {
  const st = useStore.getState();
  try {
    const p = await api.addSampleConnection();
    await st.refreshConnections();
    st.newTab({ connection_id: p.id, title: p.name, sql: sampleSql() });
  } catch (e) {
    st.toast(`The sample database could not be added: ${toError(e).message}`, "error");
  }
}
