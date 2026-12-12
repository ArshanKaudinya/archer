class ProjectStore:
    def __init__(self):
        self._projects = {}

    def add(self, project):
        self._projects[project.id] = project

    def get(self, project_id):
        return self._projects.get(project_id)

    def remove(self, project_id):
        self._projects.pop(project_id, None)

    def archive(self, project, now):
        if not project.is_archived:
            project.archived_at = now

    def list_for(self, owner_id, include_archived=False):
        return [
            p
            for p in self._projects.values()
            if p.owner_id == owner_id and (include_archived or not p.is_archived)
        ]
