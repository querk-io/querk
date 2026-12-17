CREATE TABLE customers (id int PRIMARY KEY, email text NOT NULL, region text NOT NULL, city text NOT NULL);
INSERT INTO customers SELECT g, 'User'||g||'@example.com', 'region-'||(g%20), 'city-'||(g%20)||'-'||(g%3) FROM generate_series(1,20000) g;
CREATE TABLE orders (id bigint PRIMARY KEY, customer_id int NOT NULL, status text NOT NULL, created_at timestamptz NOT NULL, total numeric NOT NULL, note text NOT NULL, attrs jsonb NOT NULL);
INSERT INTO orders SELECT g, ((g::bigint*7919)%20000+1)::int,
  CASE WHEN g%100=0 THEN 'refunded' WHEN g%10=0 THEN 'shipped' ELSE 'paid' END,
  timestamptz '2026-01-01' + g * interval '40 seconds', (g%5000)/10.0, md5(g::text), jsonb_build_object('sku', g%9000)
  FROM generate_series(1,400000) g;
CREATE TABLE order_items (id bigint PRIMARY KEY, order_id bigint NOT NULL, sku int NOT NULL, qty int NOT NULL);
INSERT INTO order_items SELECT g, (g%400000)+1, g%9000, g%5+1 FROM generate_series(1,60000) g;
CREATE TABLE carts (id int PRIMARY KEY);
INSERT INTO carts SELECT generate_series(1,400);
CREATE TABLE cart_lines (id int PRIMARY KEY, cart_id int NOT NULL REFERENCES carts ON DELETE CASCADE);
INSERT INTO cart_lines SELECT g, g%400+1 FROM generate_series(1,60000) g;
CREATE SCHEMA "Odd Schema";
CREATE TABLE "Odd Schema"."Order Log" ("userId" int NOT NULL, "Some Text" text NOT NULL);
INSERT INTO "Odd Schema"."Order Log" SELECT g%5000, md5(g::text) FROM generate_series(1,60000) g;
CREATE TABLE metrics (at timestamptz NOT NULL, v int NOT NULL) PARTITION BY RANGE (at);
CREATE TABLE metrics_1 PARTITION OF metrics FOR VALUES FROM ('2026-01-01') TO ('2026-02-01');
CREATE TABLE metrics_2 PARTITION OF metrics FOR VALUES FROM ('2026-02-01') TO ('2026-03-01');
INSERT INTO metrics SELECT timestamptz '2026-01-01' + g * interval '1 minute', g FROM generate_series(1,50000) g;
CREATE INDEX metrics_brin ON metrics_1 USING brin (at);
VACUUM ANALYZE;
