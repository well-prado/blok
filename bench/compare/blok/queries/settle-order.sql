UPDATE orders SET status = :status, charge_id = :chargeId, settled_at_ms = extract(epoch FROM clock_timestamp()) * 1000 WHERE id = :id
