// Calls into 55GMS on the same box. Every call carries MP_SHARED_SECRET,
// the same value as in 55GMS's .env; without it nothing is sent and the
// games treat everyone as a guest.
const GMS = (process.env.GMS_INTERNAL_URL || "http://127.0.0.1:8080").replace(/\/+$/, "");
const SECRET = process.env.MP_SHARED_SECRET || "";

export const gmsEnabled = SECRET.length >= 16;

// { status, body } for a JSON POST (or a GET without a body) to a 55GMS path.
export async function callGms(path, body, timeout) {
  const response = await fetch(`${GMS}${path}`, {
    method: body === undefined ? "GET" : "POST",
    headers: { "content-type": "application/json", "x-mp-secret": SECRET },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(timeout),
  });
  return { status: response.status, headers: response.headers, body: await response.json().catch(() => ({})) };
}
