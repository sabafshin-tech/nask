---
title: "{{ title }}"
type: api-reference
endpoint: "<endpoint-name>"
description: "One sentence: what this endpoint does and when to use it."
date: "{{ created_date }}"
status: "stable"
method: "GET | POST | PUT | PATCH | DELETE"
path: "/api/<resource>/<action>"
version: "1"
auth_required: true
author: "<name-or-role>"
related_issues: []
tags:
  - api-reference
  - <resource-group>
---

> **Redaction**: redact credentials, tokens, internal URLs, and personal data before publishing this reference. Requests and payloads commonly contain secrets.

## <HTTP method> `<path>`

<One-sentence description of what this endpoint does and when to use it.>

## Authentication

Required: `Bearer <token>` in `Authorization` header | API key in `X-API-Key` header | OAuth 2.0

<!-- See the [Authentication guide](auth-guide.md) for details. -->

## Parameters

<Document defaults and limits (e.g., max page size, rate limits) for every parameter.>

### Path parameters

| Name | Type | Required | Description |
| --- | --- | --- | --- |
| `<param>` | `string` | Yes | <description> |

### Query parameters

| Name | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `<param>` | `string` | No | `<default>` | <description and valid values> |

### Request headers

| Header | Value | Required | Description |
| --- | --- | --- | --- |
| `Content-Type` | `application/json` | Yes | <description> |

## Request body

Content-Type: `application/json`

```json
{
  "<field>": "<value>",
  "<field>": <value>
}
```

### Body fields

| Field | Type | Required | Description |
| --- | --- | --- | --- |
| `<field>` | `string` | Yes | <description> |
| `<field>` | `integer` | No | <description. Default: X> |

## Request example

<Working, copy-pasteable code examples in multiple languages — cURL + JavaScript + Python minimum. Use placeholder credentials (e.g., `YOUR_API_KEY`) — never real values.>

### cURL

```bash
curl -X <METHOD> https://api.example.com/api/<path> \
  -H "Authorization: Bearer $API_KEY" \
  -H "Content-Type: application/json" \
  -d '<JSON body>'
```

### JavaScript

```javascript
const response = await fetch('https://api.example.com/api/<path>', {
  method: '<METHOD>',
  headers: {
    'Authorization': 'Bearer YOUR_API_KEY',
    'Content-Type': 'application/json'
  },
  body: JSON.stringify({ /* ... */ })
});
const data = await response.json();
```

### Python

```python
import requests

response = requests.<method>(
    'https://api.example.com/api/<path>',
    headers={'Authorization': 'Bearer YOUR_API_KEY'},
    json={/* ... */}
)
data = response.json()
```

## Response

### Success response

**Status**: `200 OK` | `201 Created`

```json
{
  "id": "abc-123",
  "status": "complete",
  "<field>": "<value>"
}
```

### Response fields

| Field | Type | Description |
| --- | --- | --- |
| `id` | `string` | Unique identifier for the resource |
| `status` | `string` | Current status. Values: `pending`, `processing`, `complete`, `failed` |

## Status codes

| Status | Meaning |
| --- | --- |
| `200 OK` | <what this success means> |
| `201 Created` | <what this success means> |
| `400 Bad Request` | <what is wrong with the request> |
| `401 Unauthorized` | <auth failure mode> |
| `404 Not Found` | <when this occurs> |
| `429 Too Many Requests` | <rate limit exceeded — include the retry header> |

## Errors

<Every error carries a machine-readable code, a human-readable message, and guidance to fix it. Link to the error catalog if one exists.>

| Status | Code | Meaning | Fix |
| --- | --- | --- | --- |
| `400 Bad Request` | `invalid_params` | Required parameter missing or invalid | <what the caller should change> |
| `401 Unauthorized` | `unauthorized` | Invalid or missing API key | <how to obtain/attach credentials> |
| `403 Forbidden` | `forbidden` | API key does not have access to this resource | <what access to request> |
| `404 Not Found` | `not_found` | Resource does not exist | <how to check the ID> |
| `422 Unprocessable` | `validation_error` | Input failed validation | <what validation failed> |
| `429 Too Many Requests` | `rate_limited` | Rate limit exceeded | <when to retry> |

### Error body format

```json
{
  "error": {
    "code": "error_code",
    "message": "Human-readable description of the error.",
    "details": {}
  }
}
```

## Pagination

<Optional: include when the endpoint returns lists. Cursor-based pagination
is preferred over offset. Document the response shape, page-size limits,
and any `Link` headers.>

- Page size: <default and maximum>
- Cursor / offset parameter: <name and semantics>
- Link headers: <next / prev URLs, if any>

## Rate limits

<Optional: include when the API enforces limits. Document the headers, the
limits per window, and how to retry.>

| Header | Meaning |
| --- | --- |
| `X-RateLimit-Limit` | <requests per window> |
| `X-RateLimit-Remaining` | <requests left in the window> |
| `Retry-After` | <seconds until the limit resets> |

## Idempotency

<Optional: include for state-changing requests. Idempotency keys let
callers retry safely after timeouts.>

- `Idempotency-Key` header on <methods>: <key semantics and uniqueness>
- Duplicate-key behavior: <e.g. 409 Conflict, or the original response>
- Key retention: <how long keys are remembered>

## Versioning policy

<Optional: include when the API can break compatibility. State how versions
are selected and how changes are communicated.>

- Versioning scheme: <URI path vs date-based header>
- Breaking change: <definition and advance notice>
- Support window: <how long old versions are served>
- `Sunset` / `Deprecation` headers: <announced on deprecated endpoints>

## Webhooks

<Optional: include when the API delivers events. Webhook consumers must be
able to verify authenticity and replay safely.>

| Event | Payload summary | When it fires |
| --- | --- | --- |
| <event name> | <fields> | <trigger> |

- Signature verification: <algorithm and header>
- Replay window: <how long signatures stay valid>
- Delivery retries: <backoff policy>
- Event idempotency: <dedupe by event id>

## Related

<!-- - Related docs: [<related doc>](./<resource>-<action>.md) — <related endpoint or doc page> -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
