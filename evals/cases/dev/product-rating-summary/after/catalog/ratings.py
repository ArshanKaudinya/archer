from dataclasses import dataclass


@dataclass(frozen=True)
class Review:
    author_id: int
    stars: int
    verified_purchase: bool


def average_stars(reviews):
    if not reviews:
        return None
    verified = [review for review in reviews if review.verified_purchase]
    total = sum(review.stars for review in verified)
    return round(total / len(verified), 1)
