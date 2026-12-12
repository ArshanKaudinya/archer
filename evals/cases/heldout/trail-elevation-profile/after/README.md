# trailstat

Summarises a recorded hike. Give it a track with one `lat lon elevation` point per
line, in degrees and metres:

    trailstat < saturday.txt
    distance: 12.4 km
    ascent:   830 m

Ascent is the total of every climb along the way, not just the highest point minus the
lowest.
