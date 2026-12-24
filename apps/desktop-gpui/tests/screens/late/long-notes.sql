-- Clean notes far taller than the window, ending in next steps.
INSERT INTO
  sessions (id, title, created_at)
VALUES
  (
    's-long',
    'Quarterly planning',
    strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-1 days')
  );
INSERT INTO
  session_documents (
    id,
    session_id,
    kind,
    title,
    body_format,
    body,
    sort_order
  )
VALUES
  (
    's-long-summary',
    's-long',
    'summary',
    'Summary',
    'markdown',
    '# Quarterly planning

## Pricing page

- The team agreed the next step for pricing page and who owns it.
- Open questions move to the Friday review.

## Onboarding

- The team agreed the next step for onboarding and who owns it.
- Open questions move to the Friday review.

## Release train

- The team agreed the next step for release train and who owns it.
- Open questions move to the Friday review.

## Support queue

- The team agreed the next step for support queue and who owns it.
- Open questions move to the Friday review.

## Hiring

- The team agreed the next step for hiring and who owns it.
- Open questions move to the Friday review.

## Billing

- The team agreed the next step for billing and who owns it.
- Open questions move to the Friday review.

## Docs

- The team agreed the next step for docs and who owns it.
- Open questions move to the Friday review.

## Mobile app

- The team agreed the next step for mobile app and who owns it.
- Open questions move to the Friday review.

## Next steps

- [ ] Maya follows up on the pricing copy
- [ ] Sam follows up on the launch checklist
- [ ] Mina follows up on the onboarding mocks
- [ ] Riya follows up on the billing note
- [ ] Priya follows up on the last line of this note
',
    1
  );
