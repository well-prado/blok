CREATE TABLE orders (id TEXT PRIMARY KEY NOT NULL, state TEXT NOT NULL);
INSERT INTO orders (id, state) VALUES ('moves', 'pending'), ('stays', 'pending');
