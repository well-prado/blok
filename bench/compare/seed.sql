INSERT INTO orders (id, customer, amount) SELECT n::text, 'customer-' || n, n FROM generate_series(1, 10000) AS n;
