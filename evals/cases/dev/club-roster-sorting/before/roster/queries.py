def roster(db, club_id):
    return db.execute(
        "SELECT id, first_name, last_name, team, joined_on FROM members "
        "WHERE club_id = ? ORDER BY last_name, id",
        (club_id,),
    ).fetchall()
