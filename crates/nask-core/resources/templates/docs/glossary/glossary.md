---
title: "{{ title }}"
type: glossary
description: "Canonical glossary of domain terms with definitions, aliases, and relationships. One term per concept."
date: "{{ created_date }}"
status: "draft"
author: "<name-or-role>"
audience: "Domain experts and developers who need a shared vocabulary for this project"
version: "1.0.0"
changelog: |
  - 1.0.0 — Initial glossary created
related_issues: []
tags:
  - glossary
  - <domain-tag>
---

## Glossary

<One term per concept. One-sentence definitions. Prefer the domain expert's language over developer jargon.>

| Term | Definition | Context / Scope | Also known as |
| --- | --- | --- | --- |
| **Term** | One-sentence definition. | Where this term applies (e.g., billing, shipping). | alias1, alias2 |

## Relationships

<How terms relate to each other, with cardinality.>

- A **Thing** produces one or more **OtherThings**.
- Each **OtherThing** belongs to exactly one **Thing**.
- A **ThirdThing** references zero or more **Things**.

## Example dialogue

<A short exchange between a domain expert and a developer that illustrates how these terms are used in conversation.>

> **Domain expert:** "When a customer places an order..."
> **Developer:** "So an order is created. Does each order produce exactly one invoice?"
> **Domain expert:** "No — one order can produce multiple invoices if split across shipments."

## Flagged ambiguities

<When a term cannot be resolved cleanly, document the conflict.>

| Term | Conflict | Resolution |
| --- | --- | --- |
| "Order" | Used for both purchase intent and shipment. | Use **Order** for purchase intent, **Shipment** for fulfillment. |

## Related

<!-- - Related docs: [<related doc>](./<doc-slug>.md) -->
<!-- - Related issues: [[PREFIX-xxxx]] — <relationship> -->
