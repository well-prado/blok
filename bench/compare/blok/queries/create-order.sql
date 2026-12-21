INSERT INTO orders (id, customer, amount) VALUES (:id, :customer, :amount) RETURNING id, customer, amount, status
