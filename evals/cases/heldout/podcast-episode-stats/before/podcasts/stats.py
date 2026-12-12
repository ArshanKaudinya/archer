from podcasts.models import Podcast


def total_hours(podcast: Podcast) -> float:
    return sum(episode.duration_seconds for episode in podcast.episodes) / 3600
