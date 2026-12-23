package fleet

// LitresPer100Km is the average fuel use over fills, or 0 when there are none.
func LitresPer100Km(fills []Fill) float64 {
	var litres, kilometres float64
	for _, fill := range fills {
		litres += fill.Litres
		kilometres += float64(fill.Metres) / 1000
	}
	if kilometres == 0 {
		return 0
	}
	return litres / kilometres * 100
}
