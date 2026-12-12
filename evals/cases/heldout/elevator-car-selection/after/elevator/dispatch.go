package elevator

// Car is one elevator car.
type Car struct {
	ID    int
	Floor int
	Idle  bool
}

// Pick chooses the idle car nearest to floor, the first listed on a tie.
// ok is false when every car is busy.
func Pick(cars []Car, floor int) (id int, ok bool) {
	var best *Car
	for i := range cars {
		car := &cars[i]
		if car.Idle && (best == nil || distance(car.Floor, floor) < distance(best.Floor, floor)) {
			best = car
		}
	}
	if best == nil {
		return 0, false
	}
	return best.ID, true
}

func distance(a, b int) int {
	if a > b {
		return a - b
	}
	return b - a
}
