package probe

import "github.com/google/uuid"

func Execute(input map[string]any, ctx map[string]any) (any, error) {
	sql := ctx["sql"].(func(any, ...any) (any, error))
	res, err := sql(`SELECT CAST($1 AS TEXT) AS lang, version() AS db`, input["lang"])
	if err != nil {
		return nil, err
	}
	row := res.(map[string]any)["rows"].([]any)[0].(map[string]any)
	// A third-party module from locks/go (ADR 0042).
	id := uuid.NewSHA1(uuid.NameSpaceDNS, []byte("blok.dev"))
	return map[string]any{"lang": row["lang"], "db": row["db"], "package": id.String()}, nil
}
