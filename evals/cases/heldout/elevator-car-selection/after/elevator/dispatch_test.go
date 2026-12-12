package elevator

import "testing"

func TestPickTheNearestIdleCar(t *testing.T) {
	cars := []Car{{ID: 1, Floor: 9, Idle: true}, {ID: 2, Floor: 5, Idle: false}, {ID: 3, Floor: 3, Idle: true}}
	if id, ok := Pick(cars, 5); !ok || id != 3 {
		t.Fatalf("Pick = %d, %t, want car 3", id, ok)
	}
}

func TestPickTheFirstCarOnATie(t *testing.T) {
	cars := []Car{{ID: 1, Floor: 7, Idle: true}, {ID: 2, Floor: 3, Idle: true}}
	if id, ok := Pick(cars, 5); !ok || id != 1 {
		t.Fatalf("Pick = %d, %t, want car 1", id, ok)
	}
}

func TestPickWhenEveryCarIsBusy(t *testing.T) {
	cars := []Car{{ID: 1, Floor: 0, Idle: false}}
	if _, ok := Pick(cars, 2); ok {
		t.Fatal("Pick found a car, want none")
	}
}
