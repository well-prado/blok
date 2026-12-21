INSERT INTO orders (id, amount, status) VALUES (:id, :amount, 'reserved') ON CONFLICT (id) DO NOTHING
