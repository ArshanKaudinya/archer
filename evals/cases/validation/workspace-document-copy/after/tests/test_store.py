from docs_app.models import Workspace
from docs_app.store import Store


def test_a_copy_has_its_own_id_and_the_same_body():
    store = Store()
    store.add_workspace(Workspace(1, "Design", {7}))
    store.add_workspace(Workspace(2, "Sales", {7}))
    original = store.create_document(1, "Pricing", "Seats cost 12 a month.")

    copy = store.copy_document(original, 2, "Pricing for sales")

    assert copy.id != original.id
    assert (copy.workspace_id, copy.title, copy.body) == (2, "Pricing for sales", original.body)
    assert store.document(original.id) == original
