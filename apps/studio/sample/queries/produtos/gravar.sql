INSERT INTO produtos (sku, preco) VALUES (:sku, :preco) ON CONFLICT (sku) DO UPDATE SET preco = excluded.preco RETURNING sku;
