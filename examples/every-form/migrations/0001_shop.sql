CREATE TABLE orders (id TEXT PRIMARY KEY, status TEXT NOT NULL);
-- What the bank really did, written by the bank's own handlers: the witness of the Studio's answers.
CREATE TABLE bank (step TEXT NOT NULL, order_id TEXT NOT NULL, did TEXT NOT NULL, PRIMARY KEY (step, did));
-- One line for each run of the workflows no person starts.
CREATE TABLE heard (id TEXT PRIMARY KEY, who TEXT NOT NULL, what TEXT NOT NULL);
