UPDATE pedidos SET estado = 'cancelado' WHERE id = :id RETURNING id;
