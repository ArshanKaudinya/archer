def normalize_email(address):
    local, _, domain = address.strip().rpartition("@")
    return f"{local}@{domain.lower()}"
