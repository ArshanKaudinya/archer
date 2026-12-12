from podcasts.models import Podcast
from podcasts.stats import total_hours


def podcast_summary(podcast: Podcast) -> dict:
    return {
        "slug": podcast.slug,
        "title": podcast.title,
        "episodes": len(podcast.episodes),
        "total_hours": round(total_hours(podcast), 1),
    }
