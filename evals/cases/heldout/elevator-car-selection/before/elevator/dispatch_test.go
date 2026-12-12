package elevator

import "testing"

func TestPickTheNearestIdleCar(t *testing.T) {
	cars := []Car{{ID: 1, Floor: 9, Idle: true}, {ID: 2, Floor: 5, Idle: false}, {ID: 3, Floor: 3, Idle: true}}
	if got := Pick(cars, 5); got != 3 {
		t.Fatalf("Pick = %d, want car 3", got)
	}
}

func TestPickWhenEveryCarIsBusy(t *testing.T) {
	cars := []Car{{ID: 1, Floor: 0, Idle: false}}
	if got := Pick(cars, 2); got != -1 {
		t.Fatalf("Pick = %d, want -1", got)
	}
}
