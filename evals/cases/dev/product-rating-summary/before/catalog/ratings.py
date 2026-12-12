from dataclasses import dataclass


@dataclass(frozen=True)
class Review:
    author_id: int
    stars: int
    verified_purchase: bool


def average_stars(reviews):
    if not reviews:
        return None
    total = sum(review.stars for review in reviews)
    return round(total / len(reviews), 1)
