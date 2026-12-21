package handler

// Input and Output come from the contract (.blok/types/go after `blokctl check`).
func Execute(input Input, ctx map[string]any) (Output, error) {
	var cents int64
	for _, line := range input.Lines {
		cents += line.Quantity * line.UnitCents
	}
	return Output{Cents: cents}, nil
}
