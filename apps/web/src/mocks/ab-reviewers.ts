import { MOCK_USERS } from './fixtures';

/** An admin or a user named in `ab.reviewers` reviews, like the server's `is_reviewer`. */
export function isMockReviewer(reviewers: readonly string[], userId: string): boolean {
  return (
    MOCK_USERS.find((u) => u.user.id === userId)?.role === 'admin' || reviewers.includes(userId)
  );
}

/** The active reviewer group: `ab.reviewers`, or every admin while it is empty (ADR-0070). */
export function mockReviewerGroup(reviewers: readonly string[]): readonly string[] {
  return reviewers.length > 0
    ? reviewers
    : MOCK_USERS.filter((u) => u.role === 'admin').map((u) => u.user.id);
}
