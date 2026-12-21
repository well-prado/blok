INSERT INTO ticks (id, orders) SELECT :id, count(*) FROM receipts
