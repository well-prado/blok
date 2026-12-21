package probe

func Execute(input map[string]any, ctx map[string]any) (any, error) {
	sql := ctx["sql"].(func(any, ...any) (any, error))
	res, err := sql(`SELECT CAST($1 AS TEXT) AS lang, version() AS db`, input["lang"])
	if err != nil {
		return nil, err
	}
	row := res.(map[string]any)["rows"].([]any)[0].(map[string]any)
	return map[string]any{"lang": row["lang"], "db": row["db"]}, nil
}
