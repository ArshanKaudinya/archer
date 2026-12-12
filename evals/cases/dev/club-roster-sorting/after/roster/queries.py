SORT_COLUMNS = {
    "name": "last_name",
    "joined": "joined_on",
    "team": "team",
}


def roster(db, club_id, sort="name", descending=False):
    column = SORT_COLUMNS.get(sort, SORT_COLUMNS["name"])
    direction = "DESC" if descending else "ASC"
    return db.execute(
        "SELECT id, first_name, last_name, team, joined_on FROM members "
        f"WHERE club_id = ? ORDER BY {column} {direction}, id",
        (club_id,),
    ).fetchall()
