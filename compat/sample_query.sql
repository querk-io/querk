SELECT o.id, o.created_at, c.email, sum(i.qty * i.price) AS refunded
FROM orders o
JOIN customers c ON c.id = o.customer_id
JOIN order_items i ON i.order_id = o.id
WHERE o.status = 'refunded'
  AND o.created_at >= '2026-08-15'
GROUP BY o.id, c.email
ORDER BY o.created_at DESC
LIMIT 50;
