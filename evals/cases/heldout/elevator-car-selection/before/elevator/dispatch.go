package elevator

// Car is one elevator car.
type Car struct {
	ID    int
	Floor int
	Idle  bool
}

// Pick chooses the car to answer a call from floor, or returns -1 when every car is busy.
func Pick(cars []Car, floor int) int {
	best := -1
	bestDistance := 0
	for i, car := range cars {
		if !car.Idle {
			continue
		}
		d := car.Floor - floor
		if d < 0 {
			d = -d
		}
		if best == -1 || d < bestDistance {
			best = i
			bestDistance = d
		}
	}
	if best == -1 {
		return -1
	}
	return cars[best].ID
}
