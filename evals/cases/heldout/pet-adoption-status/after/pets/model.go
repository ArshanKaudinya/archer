package pets

// Status is where a pet is in the adoption process.
type Status string

const (
	Available Status = "available"
	Reserved  Status = "reserved"
	Adopted   Status = "adopted"
)

// Valid reports whether s is one of the statuses above.
func (s Status) Valid() bool {
	return s == Available || s == Reserved || s == Adopted
}

// Pet is an animal in the shelter's care.
type Pet struct {
	ID      int64  `json:"id"`
	Name    string `json:"name"`
	Species string `json:"species"`
	Status  Status `json:"status"`
}
