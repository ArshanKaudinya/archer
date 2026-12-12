from catalog.ratings import average_stars


def rating_badge(product):
    average = average_stars(product.reviews)
    if average is None:
        return "No ratings yet"
    return f"{average} out of 5 ({len(product.reviews)} reviews)"
