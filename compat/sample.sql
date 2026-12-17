-- The data behind querk.io/sample. Takes about a minute on a laptop.
CREATE TABLE customers (id int PRIMARY KEY, email text NOT NULL, country text NOT NULL);
INSERT INTO customers SELECT g, 'customer' || g || '@example.com', (ARRAY['US','DE','NL','FR','GB'])[g % 5 + 1] FROM generate_series(1, 100000) g;
CREATE TABLE orders (id bigint PRIMARY KEY, customer_id int NOT NULL REFERENCES customers, status text NOT NULL, created_at timestamptz NOT NULL);
INSERT INTO orders SELECT g, (g::bigint * 7919 % 100000) + 1, CASE WHEN g % 50 = 0 THEN 'refunded' WHEN g % 10 = 0 THEN 'pending' ELSE 'paid' END,
  timestamptz '2026-01-01' + g * interval '10 seconds' FROM generate_series(1, 2000000) g;
CREATE TABLE order_items (id bigint PRIMARY KEY, order_id bigint NOT NULL REFERENCES orders, sku int NOT NULL, qty int NOT NULL, price numeric(10,2) NOT NULL);
INSERT INTO order_items SELECT g, (g::bigint * 104729 % 2000000) + 1, g % 5000, g % 4 + 1, (g % 9000) / 100.0 + 1 FROM generate_series(1, 6000000) g;
VACUUM ANALYZE;
