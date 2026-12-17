/** Answers for the two post-abort / end-of-install cleanup questions. */
export type CleanupAnswer = "yes" | "no" | "dismiss";

export type CleanupQuestionId = "downloads" | "snapshots";

export interface CleanupQuestion {
  id: CleanupQuestionId;
  title: string;
  prompt: string;
}

export interface CleanupDecision {
  deleteDownloads: boolean;
  deleteSnapshots: boolean;
}

export const ABORT_CLEANUP_QUESTIONS: CleanupQuestion[] = [
  {
    id: "downloads",
    title: "Delete downloaded mods?",
    prompt: "Delete all downloaded mod zip files?",
  },
  {
    id: "snapshots",
    title: "Delete snapshots?",
    prompt: "Delete all snapshots?",
  },
];

export const END_CLEANUP_QUESTIONS: CleanupQuestion[] = ABORT_CLEANUP_QUESTIONS;

/** Only an explicit yes deletes that set. No or dismiss leaves it in place. */
export function shouldDeleteOnAnswer(answer: CleanupAnswer): boolean {
  return answer === "yes";
}

export function cleanupDecisionFromAnswers(
  downloads: CleanupAnswer,
  snapshots: CleanupAnswer,
): CleanupDecision {
  return {
    deleteDownloads: shouldDeleteOnAnswer(downloads),
    deleteSnapshots: shouldDeleteOnAnswer(snapshots),
  };
}

export function cleanupQuestionIds(questions: CleanupQuestion[]): CleanupQuestionId[] {
  return questions.map((q) => q.id);
}
