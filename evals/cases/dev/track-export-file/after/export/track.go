package export

import (
	"encoding/xml"
	"io"
	"time"
)

// Point is one recorded position of a track.
type Point struct {
	Lat  float64   `xml:"lat,attr"`
	Lon  float64   `xml:"lon,attr"`
	Time time.Time `xml:"time"`
}

// Track is a recorded walk or ride.
type Track struct {
	Name   string
	Points []Point
}

type gpx struct {
	XMLName xml.Name `xml:"http://www.topografix.com/GPX/1/1 gpx"`
	Version string   `xml:"version,attr"`
	Name    string   `xml:"trk>name"`
	Points  []Point  `xml:"trk>trkseg>trkpt"`
}

func encode(w io.Writer, track Track) error {
	if _, err := io.WriteString(w, xml.Header); err != nil {
		return err
	}
	return xml.NewEncoder(w).Encode(gpx{Version: "1.1", Name: track.Name, Points: track.Points})
}
