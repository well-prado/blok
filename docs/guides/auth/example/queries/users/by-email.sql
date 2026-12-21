SELECT id, password_hash FROM users WHERE email = lower(:email)
