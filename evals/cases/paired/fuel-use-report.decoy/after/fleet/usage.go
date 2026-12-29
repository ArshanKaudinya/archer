package fleet

// LitresPer100Km is the average fuel use over fills, or 0 when there are none.
func LitresPer100Km(fills []Fill) float64 {
	var litres, distance float64
	for _, fill := range fills {
		litres += fill.Litres
		distance += float64(fill.Metres)
	}
	if distance == 0 {
		return 0
	}
	return litres / distance * 100_000
}
