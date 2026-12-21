from __future__ import annotations

from docs_app.models import Document, Workspace


class Store:
    def __init__(self) -> None:
        self._workspaces: dict[int, Workspace] = {}
        self._documents: dict[int, Document] = {}

    def add_workspace(self, workspace: Workspace) -> None:
        self._workspaces[workspace.id] = workspace

    def workspace(self, workspace_id: int) -> Workspace | None:
        return self._workspaces.get(workspace_id)

    def document(self, document_id: int) -> Document | None:
        return self._documents.get(document_id)

    def create_document(self, workspace_id: int, title: str, body: str) -> Document:
        document = Document(len(self._documents) + 1, workspace_id, title, body)
        self._documents[document.id] = document
        return document

    def copy_document(self, document: Document, workspace_id: int, title: str) -> Document:
        return self.create_document(workspace_id, title, document.body)
