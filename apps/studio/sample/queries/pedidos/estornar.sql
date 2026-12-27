UPDATE saldo SET valor = valor - :total WHERE id = 1 RETURNING valor;
