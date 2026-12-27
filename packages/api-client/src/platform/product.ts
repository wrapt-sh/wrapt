/*
 * The product analytics DTOs (DT6a D2), the way `web.ts` does it: every type is the generated
 * OpenAPI schema (`components['schemas']`), nothing is mirrored by hand. They live in this package
 * because the MSW mocks and the tests read them and may not import `src/modules/**`.
 */
import type { components } from '../generated/schema.ts';

type Schemas = components['schemas'];

export type CreateDashboard = Schemas['CreateDashboard'];
export type CreateInsight = Schemas['CreateInsight'];
export type Dashboard = Schemas['Dashboard'];
export type DashboardCard = Schemas['DashboardCard'];
export type DashboardList = Schemas['DashboardList'];
export type InsightKind = Schemas['InsightKind'];
export type InsightList = Schemas['InsightList'];
export type SavedInsight = Schemas['SavedInsight'];
export type UpdateDashboard = Schemas['UpdateDashboard'];
export type UpdateInsight = Schemas['UpdateInsight'];
export type IngestHealth = Schemas['IngestHealth'];
export type IngestReasonCount = Schemas['ReasonCount'];
export type IngestSdkVersion = Schemas['SdkVersionCount'];
export type Workspace = Schemas['Workspace'];
export type WorkspaceColumn = Schemas['WorkspaceColumn'];
export type WorkspaceCompany = Schemas['WorkspaceCompany'];
export type WorkspaceDay = Schemas['WorkspaceDay'];
export type WorkspaceDetail = Schemas['WorkspaceDetail'];
export type WorkspaceList = Schemas['WorkspaceList'];
export type WorkspaceMetricValue = Schemas['WorkspaceMetricValue'];
export type WorkspaceRevenue = Schemas['WorkspaceRevenue'];
export type WorkspaceStage = Schemas['WorkspaceStage'];
