INSERT INTO pedidos (cliente, total, estado) VALUES (:cliente, :total, 'aberto') RETURNING id, total;
