const MAX_ATTEMPTS = 5;

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function retryDelayMs(response, attempt) {
  const retryAfter = Number(response.headers.get("retry-after"));
  if (response.status === 429 && Number.isFinite(retryAfter) && retryAfter > 0) {
    return retryAfter;
  }
  return 2 ** attempt * 1000;
}

async function deliver(endpoint, event) {
  for (let attempt = 1; attempt <= MAX_ATTEMPTS; attempt += 1) {
    const response = await fetch(endpoint, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(event),
    });
    if (response.ok) {
      return true;
    }
    await sleep(retryDelayMs(response, attempt));
  }
  return false;
}

module.exports = { deliver };
