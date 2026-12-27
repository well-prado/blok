CREATE TABLE clientes (id INTEGER PRIMARY KEY, nome TEXT NOT NULL, email TEXT NOT NULL, pedidos INTEGER NOT NULL);
CREATE TABLE pedidos (id INTEGER PRIMARY KEY, cliente INTEGER NOT NULL, total INTEGER NOT NULL, estado TEXT NOT NULL);
CREATE TABLE saldo (id INTEGER PRIMARY KEY, valor INTEGER NOT NULL);
CREATE TABLE produtos (sku TEXT PRIMARY KEY, preco INTEGER NOT NULL);
INSERT INTO saldo (id, valor) VALUES (1, 0);
INSERT INTO clientes (id, nome, email, pedidos) VALUES (118, 'Ana Lima', 'ana@exemplo.com', 12), (119, 'Caio Reis', 'caio@exemplo.com', 3), (120, 'Eva Nunes', 'eva@exemplo.com', 7), (121, 'Davi Melo', 'davi@exemplo.com', 1);
