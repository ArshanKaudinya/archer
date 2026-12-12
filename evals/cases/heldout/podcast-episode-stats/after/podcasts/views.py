from podcasts.models import Podcast
from podcasts.stats import average_episode_minutes, total_hours


def podcast_summary(podcast: Podcast) -> dict:
    return {
        "slug": podcast.slug,
        "title": podcast.title,
        "episodes": len(podcast.episodes),
        "total_hours": round(total_hours(podcast), 1),
        "average_minutes": round(average_episode_minutes(podcast)),
    }
