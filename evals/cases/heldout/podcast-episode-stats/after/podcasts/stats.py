from podcasts.models import Podcast


def total_hours(podcast: Podcast) -> float:
    return sum(episode.duration_seconds for episode in podcast.episodes) / 3600


def average_episode_minutes(podcast: Podcast) -> float:
    total_seconds = sum(episode.duration_seconds for episode in podcast.episodes)
    return total_seconds / len(podcast.episodes) / 60
