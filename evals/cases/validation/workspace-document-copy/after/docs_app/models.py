from dataclasses import dataclass, field


@dataclass
class Workspace:
    id: int
    name: str
    member_ids: set = field(default_factory=set)


@dataclass
class Document:
    id: int
    workspace_id: int
    title: str
    body: str
