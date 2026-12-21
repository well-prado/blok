INSERT INTO orders (id, customer, amount, status, requested_at_ms)
VALUES (:id, :customer, :amount, 'reserved', :requestedAt) ON CONFLICT (id) DO NOTHING
