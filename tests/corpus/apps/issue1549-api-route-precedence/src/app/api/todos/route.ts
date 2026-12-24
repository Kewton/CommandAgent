/**
 * /api/todos route handlers.
 *
 * - GET  -> { items: Todo[] }            (200)
 * - POST -> { item: Todo }               (201) created record
 *
 * Error paths always return JSON of shape ApiErrorResponse ({ error,
 * details? }) — never HTML or plain text:
 * 400 invalid/empty payloads or malformed JSON, 500 store failures.
 */

import { NextResponse } from "next/server";

import type {
  ApiErrorResponse,
  ApiItemResponse,
  ApiListResponse,
  TodoCreateInput,
} from "@/lib/types";
import {
  ValidationError,
  addTodo,
  loadTodos,
  readErrorResponse,
} from "@/lib/server-store";

export const runtime = "nodejs";

export async function GET(): Promise<NextResponse> {
  try {
    const todos = await loadTodos();
    const body: ApiListResponse = { items: todos };
    return NextResponse.json(body, { status: 200 });
  } catch (error) {
    const { status, body } = readErrorResponse(error);
    const apiError: ApiErrorResponse = { ...body };
    return NextResponse.json(apiError, { status });
  }
}

export async function POST(request: Request): Promise<NextResponse> {
  let parsed: unknown;
  try {
    parsed = await request.json();
  } catch {
    const apiError: ApiErrorResponse = {
      error: "Invalid JSON body",
      details: "Request body could not be parsed as JSON",
    };
    return NextResponse.json(apiError, { status: 400 });
  }

  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
    const apiError: ApiErrorResponse = {
      error: "Invalid request body",
      details: "Expected a JSON object with a title field",
    };
    return NextResponse.json(apiError, { status: 400 });
  }

  const input = parsed as Partial<TodoCreateInput>;

  try {
    const item = await addTodo({ title: input.title as string });
    const body: ApiItemResponse = { item };
    return NextResponse.json(body, { status: 201 });
  } catch (error) {
    if (error instanceof ValidationError) {
      const apiError: ApiErrorResponse = {
        error: error.message,
        details: error.details,
      };
      return NextResponse.json(apiError, { status: 400 });
    }
    const { status, body } = readErrorResponse(error);
    const apiError: ApiErrorResponse = { ...body };
    return NextResponse.json(apiError, { status });
  }
}