"use client";

export async function resetAll(): Promise<void> {
  const response = await fetch("/api/todos/reset", { method: "POST" });
  if (!response.ok) throw new Error("reset failed");
}
