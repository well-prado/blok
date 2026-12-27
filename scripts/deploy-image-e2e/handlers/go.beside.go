package probe

const query = `SELECT CAST($1 AS TEXT) AS lang, version() AS db`
