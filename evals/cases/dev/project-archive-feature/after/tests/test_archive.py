from datetime import datetime, timezone

from projects.models import Project
from projects.store import ProjectStore

CREATED = datetime(2024, 3, 1, tzinfo=timezone.utc)
ARCHIVED = datetime(2024, 6, 1, tzinfo=timezone.utc)


def store_with(*projects):
    store = ProjectStore()
    for project in projects:
        store.add(project)
    return store


def test_an_archived_project_is_hidden_from_the_list():
    kept, archived = Project(1, 7, "kept", CREATED), Project(2, 7, "old", CREATED)
    store = store_with(kept, archived)

    store.archive(archived, ARCHIVED)

    assert store.list_for(7) == [kept]
    assert store.list_for(7, include_archived=True) == [kept, archived]


def test_archiving_twice_keeps_the_first_time():
    project = Project(1, 7, "old", CREATED)
    store = store_with(project)

    store.archive(project, ARCHIVED)
    store.archive(project, datetime(2025, 1, 1, tzinfo=timezone.utc))

    assert project.archived_at == ARCHIVED
