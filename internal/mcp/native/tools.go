package native

import (
	"bytes"
	"encoding/json"
	"errors"
	"strconv"
	"strings"
)

// Each handler mirrors one upstream tool class (sonarqube-mcp 1.34,
// org.sonarsource.sonarqube.mcp.tools.*): the same Web API calls and the
// same response record, fields in record order. Upstream serializes with
// Jackson NON_NULL, so a nullable field is a pointer with omitempty here and
// a primitive (int, boolean) is always written.
var handlers = map[string]func(*client, args) (any, error){
	"search_my_sonarqube_projects":    searchProjects,
	"search_sonar_issues_in_projects": searchIssues,
	"change_sonar_issue_status":       changeIssueStatus,
	"get_project_quality_gate_status": projectStatus,
	"list_quality_gates":              listQualityGates,
	"get_component_measures":          componentMeasures,
	"search_metrics":                  searchMetrics,
	"show_rule":                       showRule,
	"search_security_hotspots":        searchHotspots,
	"show_security_hotspot":           showHotspot,
	"change_security_hotspot_status":  changeHotspotStatus,
	"get_duplications":                getDuplications,
	"search_duplicated_files":         searchDuplicatedFiles,
	"get_file_coverage_details":       fileCoverageDetails,
	"search_files_by_coverage":        searchFilesByCoverage,
	"list_branches":                   listBranches,
	"list_pull_requests":              listPullRequests,
}

type paging struct {
	PageIndex int `json:"pageIndex"`
	PageSize  int `json:"pageSize"`
	Total     int `json:"total"`
}

// --- projects ---

func searchProjects(c *client, a args) (any, error) {
	page, err := a.integer("pageIndex")
	if err != nil {
		return nil, err
	}
	size, err := a.integer("pageSize")
	if err != nil {
		return nil, err
	}
	p, ps := 1, 500
	if page != nil {
		p = *page
	}
	if size != nil {
		ps = *size
	}
	if ps <= 0 || ps > 500 {
		return nil, failure("Page size must be greater than 0 and less than or equal to 500")
	}
	var r struct {
		Paging     paging `json:"paging"`
		Components []struct {
			Key  *string `json:"key"`
			Name *string `json:"name"`
		} `json:"components"`
	}
	q := (&query{}).num("p", &p).num("ps", &ps).str("q", a.str("q")).val("qualifiers", "TRK")
	if err := c.get(q.path("/api/components/search"), &r); err != nil {
		return nil, err
	}
	type project struct {
		Key  *string `json:"key,omitempty"`
		Name *string `json:"name,omitempty"`
	}
	out := struct {
		Projects []project `json:"projects"`
		Paging   struct {
			paging
			HasNextPage bool `json:"hasNextPage"`
		} `json:"paging"`
	}{Projects: []project{}}
	for _, x := range r.Components {
		out.Projects = append(out.Projects, project{x.Key, x.Name})
	}
	out.Paging.paging = r.Paging
	out.Paging.HasNextPage = r.Paging.PageIndex*r.Paging.PageSize < r.Paging.Total
	return out, nil
}

func listBranches(c *client, a args) (any, error) {
	key, err := a.required("projectKey")
	if err != nil {
		return nil, err
	}
	if s := a.str("projectKey"); s != nil {
		key = *s
	}
	var r struct {
		Branches []struct {
			Name   *string `json:"name"`
			IsMain bool    `json:"isMain"`
			Status *struct {
				QualityGateStatus *string `json:"qualityGateStatus"`
			} `json:"status"`
			AnalysisDate *string `json:"analysisDate"`
			BranchID     *string `json:"branchId"`
		} `json:"branches"`
	}
	if err := c.get((&query{}).val("project", key).path("/api/project_branches/list"), &r); err != nil {
		return nil, err
	}
	type branch struct {
		Name              *string `json:"name,omitempty"`
		IsMain            bool    `json:"isMain"`
		QualityGateStatus *string `json:"qualityGateStatus,omitempty"`
		AnalysisDate      *string `json:"analysisDate,omitempty"`
		BranchID          *string `json:"branchId,omitempty"`
	}
	out := struct {
		ProjectKey    string   `json:"projectKey"`
		TotalBranches int      `json:"totalBranches"`
		Branches      []branch `json:"branches"`
	}{ProjectKey: key, Branches: []branch{}}
	for _, b := range r.Branches {
		var qg *string
		if b.Status != nil && b.Status.QualityGateStatus != nil {
			switch s := *b.Status.QualityGateStatus; s {
			case "OK", "ERROR", "WARN", "NONE":
				qg = &s
			}
		}
		out.Branches = append(out.Branches, branch{b.Name, b.IsMain, qg, b.AnalysisDate, b.BranchID})
	}
	out.TotalBranches = len(out.Branches)
	return out, nil
}

func listPullRequests(c *client, a args) (any, error) {
	key, err := a.required("projectKey")
	if err != nil {
		return nil, err
	}
	var r struct {
		PullRequests []struct {
			Key    *string `json:"key"`
			Title  *string `json:"title"`
			Branch *string `json:"branch"`
		} `json:"pullRequests"`
	}
	if err := c.get((&query{}).val("project", key).path("/api/project_pull_requests/list"), &r); err != nil {
		return nil, err
	}
	type pr struct {
		Key    *string `json:"key,omitempty"`
		Title  *string `json:"title,omitempty"`
		Branch *string `json:"branch,omitempty"`
	}
	out := struct {
		ProjectKey        string `json:"projectKey"`
		TotalPullRequests int    `json:"totalPullRequests"`
		PullRequests      []pr   `json:"pullRequests"`
	}{ProjectKey: key, PullRequests: []pr{}}
	for _, p := range r.PullRequests {
		out.PullRequests = append(out.PullRequests, pr{p.Key, p.Title, p.Branch})
	}
	out.TotalPullRequests = len(out.PullRequests)
	return out, nil
}

// --- issues ---

var (
	severities       = []string{"INFO", "LOW", "MEDIUM", "HIGH", "BLOCKER"}
	softwareQualites = []string{"MAINTAINABILITY", "RELIABILITY", "SECURITY"}
	issueStatuses    = []string{"OPEN", "CONFIRMED", "FALSE_POSITIVE", "ACCEPTED", "FIXED", "IN_SANDBOX"}
	issueTransitions = []string{"accept", "falsepositive", "reopen"}
)

func searchIssues(c *client, a args) (any, error) {
	branch, pr, err := a.branchPR()
	if err != nil {
		return nil, err
	}
	projects, files := a.list("projectKeys"), a.list("files")
	inNew := a.boolean("inNewCodePeriod")
	if inNew != nil && *inNew && len(projects)+len(files) != 1 {
		return nil, failure("'inNewCodePeriod' requires exactly one project key or file")
	}
	sev, err := a.enumList("severities", severities)
	if err != nil {
		return nil, err
	}
	qual, err := a.enumList("impactSoftwareQualities", softwareQualites)
	if err != nil {
		return nil, err
	}
	st, err := a.enumList("issueStatuses", issueStatuses)
	if err != nil {
		return nil, err
	}
	page, err := a.integer("pageIndex")
	if err != nil {
		return nil, err
	}
	size, err := a.integer("pageSize")
	if err != nil {
		return nil, err
	}
	var components []string
	if projects != nil || files != nil {
		components = append(append([]string{}, projects...), files...)
	}
	q := (&query{}).list("components", components).str("branch", branch).str("pullRequest", pr).
		list("impactSeverities", sev).list("impactSoftwareQualities", qual).list("issueStatuses", st).
		list("tags", a.list("tags")).boolean("inNewCodePeriod", inNew).list("issues", a.list("issueKey")).
		num("p", page).num("ps", size)
	var r struct {
		Paging paging `json:"paging"`
		Issues []struct {
			Key                        *string    `json:"key"`
			Rule                       *string    `json:"rule"`
			Project                    *string    `json:"project"`
			Component                  *string    `json:"component"`
			Severity                   *string    `json:"severity"`
			Status                     *string    `json:"status"`
			Message                    *string    `json:"message"`
			CleanCodeAttribute         *string    `json:"cleanCodeAttribute"`
			CleanCodeAttributeCategory *string    `json:"cleanCodeAttributeCategory"`
			Author                     *string    `json:"author"`
			CreationDate               *string    `json:"creationDate"`
			TextRange                  *textRange `json:"textRange"`
		} `json:"issues"`
	}
	if err := c.get(q.path("/api/issues/search"), &r); err != nil {
		return nil, err
	}
	type lines struct {
		StartLine int `json:"startLine"`
		EndLine   int `json:"endLine"`
	}
	type issue struct {
		Key                        *string `json:"key,omitempty"`
		Rule                       *string `json:"rule,omitempty"`
		Project                    *string `json:"project,omitempty"`
		Component                  *string `json:"component,omitempty"`
		Severity                   *string `json:"severity,omitempty"`
		Status                     *string `json:"status,omitempty"`
		Message                    *string `json:"message,omitempty"`
		CleanCodeAttribute         *string `json:"cleanCodeAttribute,omitempty"`
		CleanCodeAttributeCategory *string `json:"cleanCodeAttributeCategory,omitempty"`
		Author                     *string `json:"author,omitempty"`
		CreationDate               *string `json:"creationDate,omitempty"`
		TextRange                  *lines  `json:"textRange,omitempty"`
	}
	out := struct {
		Issues []issue `json:"issues"`
		Paging paging  `json:"paging"`
	}{Issues: []issue{}, Paging: r.Paging}
	for _, i := range r.Issues {
		var tr *lines
		if i.TextRange != nil {
			tr = &lines{deref(i.TextRange.StartLine), deref(i.TextRange.EndLine)}
		}
		out.Issues = append(out.Issues, issue{i.Key, i.Rule, i.Project, i.Component, i.Severity, i.Status, i.Message,
			i.CleanCodeAttribute, i.CleanCodeAttributeCategory, i.Author, i.CreationDate, tr})
	}
	return out, nil
}

func deref(p *int) int {
	if p == nil {
		return 0
	}
	return *p
}

func changeIssueStatus(c *client, a args) (any, error) {
	key, err := a.required("key")
	if err != nil {
		return nil, err
	}
	status, err := a.requiredEnum("status", issueTransitions)
	if err != nil {
		return nil, err
	}
	comment := a.str("comment")
	if err := c.post("/api/issues/do_transition", (&query{}).val("issue", key).val("transition", status)); err != nil {
		return nil, err
	}
	if comment != nil {
		if err := c.post("/api/issues/add_comment", (&query{}).val("issue", key).val("text", *comment)); err != nil {
			if errors.Is(err, errUnauthorized) {
				err = &apiError{msg: err.Error()}
			}
			return nil, failure("The issue status was changed to '" + status + "', but the comment could not be added: " + err.Error())
		}
	}
	return struct {
		Success   bool   `json:"success"`
		Message   string `json:"message"`
		IssueKey  string `json:"issueKey"`
		NewStatus string `json:"newStatus"`
	}{true, "The issue status was successfully changed.", key, status}, nil
}

// --- quality gates ---

func projectStatus(c *client, a args) (any, error) {
	analysisID, projectID, projectKey := a.str("analysisId"), a.str("projectId"), a.str("projectKey")
	if analysisID == nil && projectID == nil && projectKey == nil {
		return nil, failure("Either 'analysisId', 'projectId' or 'projectKey' must be provided")
	}
	branch, pr, err := a.branchPR()
	if err != nil {
		return nil, err
	}
	if projectID != nil && (branch != nil || pr != nil) {
		return nil, failure("Project ID doesn't work with branches or pull requests")
	}
	q := (&query{}).str("analysisId", analysisID).str("branch", branch).str("projectId", projectID).
		str("projectKey", projectKey).str("pullRequest", pr)
	var r struct {
		ProjectStatus struct {
			Status     *string `json:"status"`
			Conditions []struct {
				MetricKey      *string `json:"metricKey"`
				Status         *string `json:"status"`
				ErrorThreshold *string `json:"errorThreshold"`
				ActualValue    *string `json:"actualValue"`
			} `json:"conditions"`
		} `json:"projectStatus"`
	}
	if err := c.get(q.path("/api/qualitygates/project_status"), &r); err != nil {
		return nil, err
	}
	type condition struct {
		MetricKey      *string `json:"metricKey,omitempty"`
		Status         *string `json:"status,omitempty"`
		ErrorThreshold *string `json:"errorThreshold,omitempty"`
		ActualValue    *string `json:"actualValue,omitempty"`
	}
	out := struct {
		Status     *string     `json:"status,omitempty"`
		Conditions []condition `json:"conditions"`
	}{Status: r.ProjectStatus.Status, Conditions: []condition{}}
	for _, x := range r.ProjectStatus.Conditions {
		out.Conditions = append(out.Conditions, condition{x.MetricKey, x.Status, x.ErrorThreshold, x.ActualValue})
	}
	return out, nil
}

func listQualityGates(c *client, _ args) (any, error) {
	type condition struct {
		Metric *string `json:"metric,omitempty"`
		Op     *string `json:"op,omitempty"`
		Error  flexInt `json:"error"`
	}
	type gate struct {
		ID                    *int64       `json:"id,omitempty"`
		Name                  *string      `json:"name,omitempty"`
		IsDefault             bool         `json:"isDefault"`
		IsBuiltIn             bool         `json:"isBuiltIn"`
		Conditions            *[]condition `json:"conditions,omitempty"`
		CaycStatus            *string      `json:"caycStatus,omitempty"`
		HasStandardConditions *bool        `json:"hasStandardConditions,omitempty"`
		HasMQRConditions      *bool        `json:"hasMQRConditions,omitempty"`
		IsAiCodeSupported     *bool        `json:"isAiCodeSupported,omitempty"`
	}
	var r struct {
		QualityGates []gate `json:"qualitygates"`
	}
	if err := c.get("/api/qualitygates/list", &r); err != nil {
		return nil, err
	}
	out := struct {
		QualityGates []gate `json:"qualityGates"`
	}{QualityGates: []gate{}}
	out.QualityGates = append(out.QualityGates, r.QualityGates...)
	return out, nil
}

// --- measures ---

type measurePeriod struct {
	Index     *int    `json:"index"`
	Value     *string `json:"value"`
	BestValue *bool   `json:"bestValue"`
}

type apiMeasure struct {
	Metric    *string         `json:"metric"`
	Value     *string         `json:"value"`
	BestValue *bool           `json:"bestValue"`
	Periods   []measurePeriod `json:"periods"`
	Period    *measurePeriod  `json:"period"`
}

// newCodePeriod is ComponentMeasuresResponse.Measure.newCodePeriod.
func (m apiMeasure) newCodePeriod() *measurePeriod {
	if m.Period != nil {
		return m.Period
	}
	for i := range m.Periods {
		if m.Periods[i].Index != nil && *m.Periods[i].Index == 1 {
			return &m.Periods[i]
		}
	}
	if len(m.Periods) == 1 {
		return &m.Periods[0]
	}
	return nil
}

type componentMeasuresResponse struct {
	Component *struct {
		Key         *string      `json:"key"`
		Name        *string      `json:"name"`
		Description *string      `json:"description"`
		Qualifier   *string      `json:"qualifier"`
		Language    *string      `json:"language"`
		Path        *string      `json:"path"`
		Measures    []apiMeasure `json:"measures"`
	} `json:"component"`
	Metrics *[]struct {
		Key         *string `json:"key"`
		Name        *string `json:"name"`
		Description *string `json:"description"`
		Domain      *string `json:"domain"`
		Type        *string `json:"type"`
		Hidden      bool    `json:"hidden"`
		Custom      bool    `json:"custom"`
	} `json:"metrics"`
}

// measuresFor is MeasuresApi.getComponentMeasures.
func measuresFor(c *client, component string, branch *string, metrics []string, pr *string) (*componentMeasuresResponse, error) {
	q := (&query{}).val("component", component).str("branch", branch).list("metricKeys", metrics).
		str("pullRequest", pr).val("additionalFields", "metrics")
	var r componentMeasuresResponse
	if err := c.get(q.path("/api/measures/component"), &r); err != nil {
		return nil, err
	}
	return &r, nil
}

// value is a measure's value by metric, like a Collectors.toMap lookup.
func (r *componentMeasuresResponse) value(metric string) *string {
	if r == nil || r.Component == nil {
		return nil
	}
	for _, m := range r.Component.Measures {
		if m.Metric != nil && *m.Metric == metric {
			return m.Value
		}
	}
	return nil
}

func componentMeasures(c *client, a args) (any, error) {
	key, err := a.required("projectKey")
	if err != nil {
		return nil, err
	}
	if s := a.str("projectKey"); s != nil {
		key = *s
	}
	branch, pr, err := a.branchPR()
	if err != nil {
		return nil, err
	}
	r, err := measuresFor(c, key, branch, a.list("metricKeys"), pr)
	if err != nil {
		return nil, err
	}
	type component struct {
		Key         *string `json:"key,omitempty"`
		Name        *string `json:"name,omitempty"`
		Qualifier   *string `json:"qualifier,omitempty"`
		Description *string `json:"description,omitempty"`
		Language    *string `json:"language,omitempty"`
		Path        *string `json:"path,omitempty"`
	}
	type measure struct {
		Metric    *string `json:"metric,omitempty"`
		Value     *string `json:"value,omitempty"`
		Period    *int    `json:"period,omitempty"`
		BestValue *bool   `json:"bestValue,omitempty"`
	}
	type metric struct {
		Key         *string `json:"key,omitempty"`
		Name        *string `json:"name,omitempty"`
		Description *string `json:"description,omitempty"`
		Domain      *string `json:"domain,omitempty"`
		Type        *string `json:"type,omitempty"`
		Hidden      bool    `json:"hidden"`
		Custom      bool    `json:"custom"`
	}
	out := struct {
		Component component `json:"component"`
		Measures  []measure `json:"measures"`
		Metrics   *[]metric `json:"metrics,omitempty"`
	}{Measures: []measure{}}
	if r.Component == nil {
		empty := ""
		out.Component = component{Key: &empty, Name: &empty, Qualifier: &empty}
		return out, nil
	}
	rc := r.Component
	out.Component = component{rc.Key, rc.Name, rc.Qualifier, rc.Description, rc.Language, rc.Path}
	for _, m := range rc.Measures {
		switch p := m.newCodePeriod(); {
		case m.Value != nil:
			out.Measures = append(out.Measures, measure{m.Metric, m.Value, nil, m.BestValue})
		case p == nil:
			out.Measures = append(out.Measures, measure{Metric: m.Metric})
		default:
			out.Measures = append(out.Measures, measure{m.Metric, p.Value, p.Index, p.BestValue})
		}
	}
	if r.Metrics != nil {
		ms := []metric{}
		for _, m := range *r.Metrics {
			ms = append(ms, metric{m.Key, m.Name, m.Description, m.Domain, m.Type, m.Hidden, m.Custom})
		}
		out.Metrics = &ms
	}
	return out, nil
}

func searchMetrics(c *client, a args) (any, error) {
	page, err := a.integer("pageIndex")
	if err != nil {
		return nil, err
	}
	size, err := a.integer("pageSize")
	if err != nil {
		return nil, err
	}
	type metric struct {
		ID          *string `json:"id,omitempty"`
		Key         *string `json:"key,omitempty"`
		Name        *string `json:"name,omitempty"`
		Description *string `json:"description,omitempty"`
		Domain      *string `json:"domain,omitempty"`
		Type        *string `json:"type,omitempty"`
		Hidden      bool    `json:"hidden"`
		Custom      bool    `json:"custom"`
	}
	var r struct {
		Metrics []metric `json:"metrics"`
		Total   int      `json:"total"`
		P       int      `json:"p"`
		PS      int      `json:"ps"`
	}
	if err := c.get((&query{}).num("p", page).num("ps", size).path("/api/metrics/search"), &r); err != nil {
		return nil, err
	}
	out := struct {
		Metrics  []metric `json:"metrics"`
		Total    int      `json:"total"`
		Page     int      `json:"page"`
		PageSize int      `json:"pageSize"`
	}{append([]metric{}, r.Metrics...), r.Total, r.P, r.PS}
	return out, nil
}

// --- rules ---

func showRule(c *client, a args) (any, error) {
	key, err := a.required("key")
	if err != nil {
		return nil, err
	}
	type impact struct {
		SoftwareQuality *string `json:"softwareQuality,omitempty"`
		Severity        *string `json:"severity,omitempty"`
	}
	type section struct {
		Content *string `json:"content,omitempty"`
	}
	var r struct {
		Rule struct {
			Key                 *string   `json:"key"`
			Name                *string   `json:"name"`
			Severity            *string   `json:"severity"`
			Type                *string   `json:"type"`
			Lang                *string   `json:"lang"`
			LangName            *string   `json:"langName"`
			HTMLDesc            *string   `json:"htmlDesc"`
			Impacts             []impact  `json:"impacts"`
			DescriptionSections []section `json:"descriptionSections"`
		} `json:"rule"`
	}
	if err := c.get((&query{}).val("key", key).path("/api/rules/show"), &r); err != nil {
		return nil, err
	}
	rr := r.Rule
	return struct {
		Key                 *string   `json:"key,omitempty"`
		Name                *string   `json:"name,omitempty"`
		Severity            *string   `json:"severity,omitempty"`
		Type                *string   `json:"type,omitempty"`
		Lang                *string   `json:"lang,omitempty"`
		LangName            *string   `json:"langName,omitempty"`
		HTMLDesc            *string   `json:"htmlDesc,omitempty"`
		Impacts             []impact  `json:"impacts"`
		DescriptionSections []section `json:"descriptionSections"`
	}{rr.Key, rr.Name, rr.Severity, rr.Type, rr.Lang, rr.LangName, rr.HTMLDesc,
		append([]impact{}, rr.Impacts...), append([]section{}, rr.DescriptionSections...)}, nil
}

// --- security hotspots ---

var (
	hotspotStatuses    = []string{"TO_REVIEW", "REVIEWED"}
	hotspotResolutions = []string{"FIXED", "SAFE", "ACKNOWLEDGED"}
)

// textRange is SonarQube's text range; upstream copies it with boxed
// Integers, so absent parts are left out.
type textRange struct {
	StartLine   *int `json:"startLine,omitempty"`
	EndLine     *int `json:"endLine,omitempty"`
	StartOffset *int `json:"startOffset,omitempty"`
	EndOffset   *int `json:"endOffset,omitempty"`
}

type boxedPaging struct {
	PageIndex *int `json:"pageIndex,omitempty"`
	PageSize  *int `json:"pageSize,omitempty"`
	Total     *int `json:"total,omitempty"`
}

func searchHotspots(c *client, a args) (any, error) {
	if a.str("projectKey") == nil && len(a.list("hotspotKeys")) == 0 {
		return nil, failure("Either 'projectKey' or 'hotspotKeys' must be provided")
	}
	branch, pr, err := a.branchPR()
	if err != nil {
		return nil, err
	}
	status, err := a.enum("status", hotspotStatuses)
	if err != nil {
		return nil, err
	}
	resolution, err := a.enum("resolution", hotspotResolutions)
	if err != nil {
		return nil, err
	}
	page, err := a.integer("pageIndex")
	if err != nil {
		return nil, err
	}
	size, err := a.integer("pageSize")
	if err != nil {
		return nil, err
	}
	q := (&query{}).str("project", a.str("projectKey")).str("branch", branch).str("pullRequest", pr).
		list("files", a.list("files")).list("hotspots", a.list("hotspotKeys")).str("status", status).
		str("resolution", resolution).boolean("sinceLeakPeriod", a.boolean("sinceLeakPeriod")).
		boolean("onlyMine", a.boolean("onlyMine")).num("p", page).num("ps", size)
	type hotspot struct {
		Key                      *string    `json:"key,omitempty"`
		Component                *string    `json:"component,omitempty"`
		Project                  *string    `json:"project,omitempty"`
		SecurityCategory         *string    `json:"securityCategory,omitempty"`
		VulnerabilityProbability *string    `json:"vulnerabilityProbability,omitempty"`
		Status                   *string    `json:"status,omitempty"`
		Resolution               *string    `json:"resolution,omitempty"`
		Line                     *int       `json:"line,omitempty"`
		Message                  *string    `json:"message,omitempty"`
		Assignee                 *string    `json:"assignee,omitempty"`
		Author                   *string    `json:"author,omitempty"`
		CreationDate             *string    `json:"creationDate,omitempty"`
		UpdateDate               *string    `json:"updateDate,omitempty"`
		TextRange                *textRange `json:"textRange,omitempty"`
		RuleKey                  *string    `json:"ruleKey,omitempty"`
	}
	var r struct {
		Paging   boxedPaging `json:"paging"`
		Hotspots []hotspot   `json:"hotspots"`
	}
	if err := c.get(q.path("/api/hotspots/search"), &r); err != nil {
		return nil, err
	}
	return struct {
		Hotspots []hotspot   `json:"hotspots"`
		Paging   boxedPaging `json:"paging"`
	}{append([]hotspot{}, r.Hotspots...), r.Paging}, nil
}

func showHotspot(c *client, a args) (any, error) {
	key, err := a.required("hotspotKey")
	if err != nil {
		return nil, err
	}
	type location struct {
		Component *string    `json:"component,omitempty"`
		TextRange *textRange `json:"textRange,omitempty"`
		Msg       *string    `json:"msg,omitempty"`
	}
	type flow struct {
		Locations []location `json:"locations"`
	}
	type comment struct {
		Key       *string `json:"key,omitempty"`
		Login     *string `json:"login,omitempty"`
		HTMLText  *string `json:"htmlText,omitempty"`
		Markdown  *string `json:"markdown,omitempty"`
		Updatable bool    `json:"updatable"`
		CreatedAt *string `json:"createdAt,omitempty"`
	}
	type rule struct {
		Key                      *string `json:"key,omitempty"`
		Name                     *string `json:"name,omitempty"`
		SecurityCategory         *string `json:"securityCategory,omitempty"`
		VulnerabilityProbability *string `json:"vulnerabilityProbability,omitempty"`
		RiskDescription          *string `json:"riskDescription,omitempty"`
		VulnerabilityDescription *string `json:"vulnerabilityDescription,omitempty"`
		FixRecommendations       *string `json:"fixRecommendations,omitempty"`
	}
	type keyed struct {
		Key *string `json:"key"`
	}
	var r struct {
		Key                      *string    `json:"key"`
		Component                keyed      `json:"component"`
		Project                  keyed      `json:"project"`
		SecurityCategory         *string    `json:"securityCategory"`
		VulnerabilityProbability *string    `json:"vulnerabilityProbability"`
		Status                   *string    `json:"status"`
		Resolution               *string    `json:"resolution"`
		Line                     *int       `json:"line"`
		Message                  *string    `json:"message"`
		Assignee                 *string    `json:"assignee"`
		Author                   *string    `json:"author"`
		CreationDate             *string    `json:"creationDate"`
		UpdateDate               *string    `json:"updateDate"`
		TextRange                *textRange `json:"textRange"`
		Flows                    []flow     `json:"flows"`
		Comments                 []comment  `json:"comments"`
		Rule                     rule       `json:"rule"`
		CanChangeStatus          bool       `json:"canChangeStatus"`
	}
	if err := c.get((&query{}).val("hotspot", key).path("/api/hotspots/show"), &r); err != nil {
		return nil, err
	}
	sc, vp := r.SecurityCategory, r.VulnerabilityProbability
	if sc == nil {
		sc = r.Rule.SecurityCategory
	}
	if vp == nil {
		vp = r.Rule.VulnerabilityProbability
	}
	flows := []flow{}
	for _, f := range r.Flows {
		locs := []location{}
		for _, l := range f.Locations {
			tr := l.TextRange
			if tr == nil {
				tr = &textRange{}
			}
			locs = append(locs, location{l.Component, tr, l.Msg})
		}
		flows = append(flows, flow{locs})
	}
	return struct {
		Key                      *string    `json:"key,omitempty"`
		Component                *string    `json:"component,omitempty"`
		Project                  *string    `json:"project,omitempty"`
		SecurityCategory         *string    `json:"securityCategory,omitempty"`
		VulnerabilityProbability *string    `json:"vulnerabilityProbability,omitempty"`
		Status                   *string    `json:"status,omitempty"`
		Resolution               *string    `json:"resolution,omitempty"`
		Line                     *int       `json:"line,omitempty"`
		Message                  *string    `json:"message,omitempty"`
		Assignee                 *string    `json:"assignee,omitempty"`
		Author                   *string    `json:"author,omitempty"`
		CreationDate             *string    `json:"creationDate,omitempty"`
		UpdateDate               *string    `json:"updateDate,omitempty"`
		TextRange                *textRange `json:"textRange,omitempty"`
		Flows                    []flow     `json:"flows"`
		Comments                 []comment  `json:"comments"`
		Rule                     rule       `json:"rule"`
		CanChangeStatus          bool       `json:"canChangeStatus"`
	}{r.Key, r.Component.Key, r.Project.Key, sc, vp, r.Status, r.Resolution, r.Line, r.Message, r.Assignee,
		r.Author, r.CreationDate, r.UpdateDate, r.TextRange, flows, append([]comment{}, r.Comments...), r.Rule, r.CanChangeStatus}, nil
}

func changeHotspotStatus(c *client, a args) (any, error) {
	key, err := a.required("hotspotKey")
	if err != nil {
		return nil, err
	}
	status, err := a.requiredEnum("status", hotspotStatuses)
	if err != nil {
		return nil, err
	}
	comment := a.str("comment")
	resolution, err := a.enum("resolution", hotspotResolutions)
	if err != nil {
		return nil, err
	}
	if status == "REVIEWED" && resolution == nil {
		return nil, failure("Resolution is required when status is REVIEWED. Valid resolutions: " + strings.Join(hotspotResolutions, ", "))
	}
	if status == "TO_REVIEW" && resolution != nil {
		return nil, failure("Resolution should not be provided when status is TO_REVIEW")
	}
	form := (&query{}).val("hotspot", key).val("status", status).str("resolution", resolution).str("comment", comment)
	if err := c.post("/api/hotspots/change_status", form); err != nil {
		return nil, err
	}
	return struct {
		Success       bool    `json:"success"`
		Message       string  `json:"message"`
		HotspotKey    string  `json:"hotspotKey"`
		NewStatus     string  `json:"newStatus"`
		NewResolution *string `json:"newResolution,omitempty"`
	}{true, "The Security Hotspot status was successfully changed.", key, status, resolution}, nil
}

// --- duplications ---

type fileInfo struct {
	Key  *string `json:"key"`
	Name *string `json:"name"`
}

// orderedFiles keeps the files object's key order, as Gson's map does.
type orderedFiles struct {
	keys []string
	vals map[string]fileInfo
}

func (o *orderedFiles) UnmarshalJSON(b []byte) error {
	o.vals = map[string]fileInfo{}
	if string(bytes.TrimSpace(b)) == "null" {
		return nil
	}
	dec := json.NewDecoder(bytes.NewReader(b))
	if _, err := dec.Token(); err != nil {
		return err
	}
	for dec.More() {
		t, err := dec.Token()
		if err != nil {
			return err
		}
		k, _ := t.(string)
		var f fileInfo
		if err := dec.Decode(&f); err != nil {
			return err
		}
		if _, seen := o.vals[k]; !seen {
			o.keys = append(o.keys, k)
		}
		o.vals[k] = f
	}
	return nil
}

func getDuplications(c *client, a args) (any, error) {
	key, err := a.required("key")
	if err != nil {
		return nil, err
	}
	branch, pr, err := a.branchPR()
	if err != nil {
		return nil, err
	}
	var r struct {
		Duplications []struct {
			Blocks []struct {
				From int    `json:"from"`
				Size int    `json:"size"`
				Ref  string `json:"_ref"`
			} `json:"blocks"`
		} `json:"duplications"`
		Files orderedFiles `json:"files"`
	}
	q := (&query{}).val("key", key).str("branch", branch).str("pullRequest", pr)
	if err := c.get(q.path("/api/duplications/show"), &r); err != nil {
		return nil, err
	}
	type block struct {
		From     int     `json:"from"`
		Size     int     `json:"size"`
		FileName *string `json:"fileName,omitempty"`
		FileKey  *string `json:"fileKey,omitempty"`
	}
	type duplication struct {
		Blocks []block `json:"blocks"`
	}
	type file struct {
		Key  *string `json:"key,omitempty"`
		Name *string `json:"name,omitempty"`
	}
	out := struct {
		Duplications []duplication `json:"duplications"`
		Files        []file        `json:"files"`
	}{Duplications: []duplication{}, Files: []file{}}
	empty := ""
	for _, d := range r.Duplications {
		bs := []block{}
		for _, b := range d.Blocks {
			name, fkey := &empty, &empty
			if f, ok := r.Files.vals[b.Ref]; ok {
				name, fkey = f.Name, f.Key
			}
			bs = append(bs, block{b.From, b.Size, name, fkey})
		}
		out.Duplications = append(out.Duplications, duplication{bs})
	}
	for _, k := range r.Files.keys {
		f := r.Files.vals[k]
		out.Files = append(out.Files, file{f.Key, f.Name})
	}
	return out, nil
}

type treeComponent struct {
	Key      *string `json:"key"`
	Name     *string `json:"name"`
	Path     *string `json:"path"`
	Measures *[]struct {
		Metric *string `json:"metric"`
		Value  *string `json:"value"`
	} `json:"measures"`
}

// measure is the first value for metric, and whether the metric is there.
func (t treeComponent) measure(metric string) (*string, bool) {
	if t.Measures == nil {
		return nil, false
	}
	for _, m := range *t.Measures {
		if m.Metric != nil && *m.Metric == metric {
			return m.Value, true
		}
	}
	return nil, false
}

type treeResponse struct {
	Components []treeComponent `json:"components"`
	Paging     paging          `json:"paging"`
}

// tree is MeasuresApi.getComponentTree (parameters in upstream's order).
func tree(c *client, component string, branch *string, metrics []string, pr *string, qualifiers, strategy string,
	sort, metricSort *string, asc *bool, page, size *int, additional *string) (*treeResponse, error) {
	q := (&query{}).val("component", component).str("branch", branch).list("metricKeys", metrics).
		str("pullRequest", pr).val("qualifiers", qualifiers).num("ps", size).num("p", page).val("strategy", strategy).
		str("s", sort).str("metricSort", metricSort).boolean("asc", asc).str("additionalFields", additional)
	var r treeResponse
	if err := c.get(q.path("/api/measures/component_tree"), &r); err != nil {
		return nil, err
	}
	return &r, nil
}

func parseInt(v *string) *int {
	if v == nil {
		return nil
	}
	n, err := strconv.ParseInt(*v, 10, 32)
	if err != nil {
		return nil
	}
	i := int(n)
	return &i
}

func parseDouble(v *string) *float64 {
	if v == nil || *v == "" {
		return nil
	}
	f, err := strconv.ParseFloat(*v, 64)
	if err != nil {
		return nil
	}
	return &f
}

var duplicationMetrics = []string{"duplicated_lines", "duplicated_blocks", "duplicated_lines_density"}

func searchDuplicatedFiles(c *client, a args) (any, error) {
	key, err := a.required("projectKey")
	if err != nil {
		return nil, err
	}
	if s := a.str("projectKey"); s != nil {
		key = *s
	}
	branch, pr, err := a.branchPR()
	if err != nil {
		return nil, err
	}
	size, err := a.integer("pageSize")
	if err != nil {
		return nil, err
	}
	page, err := a.integer("pageIndex")
	if err != nil {
		return nil, err
	}
	type dupFile struct {
		Key                    *string `json:"key,omitempty"`
		Name                   *string `json:"name,omitempty"`
		Path                   *string `json:"path,omitempty"`
		DuplicatedLines        *int    `json:"duplicatedLines,omitempty"`
		DuplicatedBlocks       *int    `json:"duplicatedBlocks,omitempty"`
		DuplicatedLinesDensity *string `json:"duplicatedLinesDensity,omitempty"`
	}
	type summary struct {
		TotalDuplicatedLines      *int    `json:"totalDuplicatedLines,omitempty"`
		TotalDuplicatedBlocks     *int    `json:"totalDuplicatedBlocks,omitempty"`
		OverallDuplicationDensity *string `json:"overallDuplicationDensity,omitempty"`
	}
	type result struct {
		Files   []dupFile `json:"files"`
		Paging  paging    `json:"paging"`
		Summary *summary  `json:"summary,omitempty"`
	}
	hasDup := func(t treeComponent) bool {
		v, _ := t.measure("duplicated_lines")
		return v != nil && *v != "0" && *v != "0.0"
	}
	toFile := func(t treeComponent) dupFile {
		l, _ := t.measure("duplicated_lines")
		b, _ := t.measure("duplicated_blocks")
		d, _ := t.measure("duplicated_lines_density")
		return dupFile{t.Key, t.Name, t.Path, parseInt(l), parseInt(b), d}
	}
	sum := func(m *componentMeasuresResponse) *summary {
		if m.Component == nil || m.Component.Measures == nil {
			return nil
		}
		lines, blocks, density := parseInt(m.value("duplicated_lines")), parseInt(m.value("duplicated_blocks")), m.value("duplicated_lines_density")
		if lines == nil && blocks == nil && density == nil {
			return nil
		}
		return &summary{lines, blocks, density}
	}
	metricsAdditional := "metrics"
	if size != nil || page != nil {
		ps, p := 500, 1
		if size != nil {
			ps = *size
		}
		if page != nil {
			p = *page
		}
		if ps <= 0 || ps > 500 {
			return nil, failure("Page size must be between 1 and 500")
		}
		if p <= 0 {
			return nil, failure("Page index must be greater than 0")
		}
		pm, err := measuresFor(c, key, branch, duplicationMetrics, pr)
		if err != nil {
			return nil, err
		}
		t, err := tree(c, key, branch, duplicationMetrics, pr, "FIL", "leaves", nil, nil, nil, &p, &ps, &metricsAdditional)
		if err != nil {
			return nil, err
		}
		out := result{Files: []dupFile{}, Paging: t.Paging, Summary: sum(pm)}
		for _, x := range t.Components {
			if hasDup(x) {
				out.Files = append(out.Files, toFile(x))
			}
		}
		return out, nil
	}
	pm, err := measuresFor(c, key, branch, duplicationMetrics, pr)
	if err != nil {
		return nil, err
	}
	out := result{Files: []dupFile{}, Summary: sum(pm)}
	ps := 500
	for p := 1; p <= 20; p++ {
		t, err := tree(c, key, branch, duplicationMetrics, pr, "FIL", "leaves", nil, nil, nil, &p, &ps, &metricsAdditional)
		if err != nil {
			return nil, err
		}
		if len(t.Components) == 0 {
			break
		}
		for _, x := range t.Components {
			if hasDup(x) {
				out.Files = append(out.Files, toFile(x))
			}
		}
		if p*ps >= t.Paging.Total {
			break
		}
	}
	out.Paging = paging{1, len(out.Files), len(out.Files)}
	return out, nil
}

// --- coverage ---

func fileCoverageDetails(c *client, a args) (any, error) {
	key, err := a.required("key")
	if err != nil {
		return nil, err
	}
	branch, pr, err := a.branchPR()
	if err != nil {
		return nil, err
	}
	var r struct {
		Sources []struct {
			Line              int  `json:"line"`
			LineHits          *int `json:"lineHits"`
			Conditions        *int `json:"conditions"`
			CoveredConditions *int `json:"coveredConditions"`
		} `json:"sources"`
	}
	q := (&query{}).val("key", key).str("branch", branch).str("pullRequest", pr)
	if err := c.get(q.path("/api/sources/lines"), &r); err != nil {
		if errors.Is(err, errUnauthorized) {
			return nil, err
		}
		return nil, failure("Failed to retrieve coverage details: " + err.Error())
	}
	var filePath *string
	if _, after, ok := strings.Cut(key, ":"); ok {
		filePath = &after
	}
	type uncovered struct {
		LineNumber int `json:"lineNumber"`
	}
	type partial struct {
		LineNumber          int `json:"lineNumber"`
		TotalConditions     int `json:"totalConditions"`
		CoveredConditions   int `json:"coveredConditions"`
		UncoveredConditions int `json:"uncoveredConditions"`
	}
	var coverable, covered, totalCond, coveredCond int
	unc, parts := []uncovered{}, []partial{}
	for _, l := range r.Sources {
		if l.LineHits != nil {
			coverable++
			if *l.LineHits != 0 {
				covered++
			} else {
				unc = append(unc, uncovered{l.Line})
			}
		}
		tc, cc := deref(l.Conditions), deref(l.CoveredConditions)
		totalCond += tc
		coveredCond += cc
		partialCov := l.Conditions != nil && tc > 0 && l.CoveredConditions != nil && cc > 0 && cc < tc
		noCov := l.Conditions != nil && tc > 0 && (l.CoveredConditions == nil || cc == 0)
		if partialCov || noCov {
			parts = append(parts, partial{l.Line, tc, cc, tc - cc})
		}
	}
	linePct, branchPct := 100.0, 100.0
	if coverable > 0 {
		linePct = float64(covered) * 100.0 / float64(coverable)
	}
	if totalCond > 0 {
		branchPct = float64(coveredCond) * 100.0 / float64(totalCond)
	}
	return struct {
		FileKey  string  `json:"fileKey"`
		FilePath *string `json:"filePath,omitempty"`
		Summary  struct {
			TotalLines            int     `json:"totalLines"`
			CoverableLines        int     `json:"coverableLines"`
			CoveredLines          int     `json:"coveredLines"`
			UncoveredLines        int     `json:"uncoveredLines"`
			LineCoveragePercent   jdouble `json:"lineCoveragePercent"`
			TotalConditions       int     `json:"totalConditions"`
			CoveredConditions     int     `json:"coveredConditions"`
			UncoveredConditions   int     `json:"uncoveredConditions"`
			BranchCoveragePercent jdouble `json:"branchCoveragePercent"`
		} `json:"summary"`
		UncoveredLines            []uncovered `json:"uncoveredLines"`
		PartiallyConditionalLines []partial   `json:"partiallyConditionalLines"`
	}{FileKey: key, FilePath: filePath, Summary: struct {
		TotalLines            int     `json:"totalLines"`
		CoverableLines        int     `json:"coverableLines"`
		CoveredLines          int     `json:"coveredLines"`
		UncoveredLines        int     `json:"uncoveredLines"`
		LineCoveragePercent   jdouble `json:"lineCoveragePercent"`
		TotalConditions       int     `json:"totalConditions"`
		CoveredConditions     int     `json:"coveredConditions"`
		UncoveredConditions   int     `json:"uncoveredConditions"`
		BranchCoveragePercent jdouble `json:"branchCoveragePercent"`
	}{len(r.Sources), coverable, covered, coverable - covered, jdouble(linePct), totalCond, coveredCond, totalCond - coveredCond, jdouble(branchPct)},
		UncoveredLines: unc, PartiallyConditionalLines: parts}, nil
}

func searchFilesByCoverage(c *client, a args) (any, error) {
	key, err := a.required("projectKey")
	if err != nil {
		return nil, err
	}
	if s := a.str("projectKey"); s != nil {
		key = *s
	}
	branch, pr, err := a.branchPR()
	if err != nil {
		return nil, err
	}
	maxCov, err := a.double("maxCoverage")
	if err != nil {
		return nil, err
	}
	page, err := a.integer("pageIndex")
	if err != nil {
		return nil, err
	}
	size, err := a.integer("pageSize")
	if err != nil {
		return nil, err
	}
	if maxCov != nil && (*maxCov < 0 || *maxCov > 100) {
		return nil, failure("maxCoverage must be between 0 and 100")
	}
	p, ps := 1, 100
	if page != nil && *page > 0 {
		p = *page
	}
	if size != nil && *size > 0 {
		ps = min(*size, 500)
	}
	pm, err := measuresFor(c, key, branch, []string{"coverage", "lines_to_cover", "uncovered_lines"}, pr)
	if err != nil {
		return nil, err
	}
	sort, metricSort, asc := "metric", "coverage", true
	t, err := tree(c, key, branch, []string{"coverage", "line_coverage", "branch_coverage", "lines_to_cover",
		"uncovered_lines", "conditions_to_cover", "uncovered_conditions"}, pr, "FIL", "all", &sort, &metricSort, &asc, &p, &ps, nil)
	if err != nil {
		return nil, err
	}
	type summary struct {
		Coverage       *jdouble `json:"coverage,omitempty"`
		LinesToCover   *int     `json:"linesToCover,omitempty"`
		UncoveredLines *int     `json:"uncoveredLines,omitempty"`
	}
	type file struct {
		Key                 *string  `json:"key,omitempty"`
		Path                *string  `json:"path,omitempty"`
		Coverage            *jdouble `json:"coverage,omitempty"`
		LineCoverage        *jdouble `json:"lineCoverage,omitempty"`
		BranchCoverage      *jdouble `json:"branchCoverage,omitempty"`
		LinesToCover        *int     `json:"linesToCover,omitempty"`
		UncoveredLines      *int     `json:"uncoveredLines,omitempty"`
		ConditionsToCover   *int     `json:"conditionsToCover,omitempty"`
		UncoveredConditions *int     `json:"uncoveredConditions,omitempty"`
	}
	var sum *summary
	if pm.Component != nil && pm.Component.Measures != nil {
		sum = &summary{jd(parseDouble(pm.value("coverage"))), parseInt(pm.value("lines_to_cover")), parseInt(pm.value("uncovered_lines"))}
	}
	files := []file{}
	for _, x := range t.Components {
		m := func(k string) *string { v, _ := x.measure(k); return v }
		cov := parseDouble(m("coverage"))
		if cov == nil || (maxCov != nil && *cov > *maxCov) {
			continue
		}
		path := x.Path
		if path == nil {
			path = x.Name
		}
		files = append(files, file{x.Key, path, jd(cov), jd(parseDouble(m("line_coverage"))), jd(parseDouble(m("branch_coverage"))),
			parseInt(m("lines_to_cover")), parseInt(m("uncovered_lines")), parseInt(m("conditions_to_cover")), parseInt(m("uncovered_conditions"))})
	}
	return struct {
		ProjectKey     string   `json:"projectKey"`
		TotalFiles     int      `json:"totalFiles"`
		FilesReturned  int      `json:"filesReturned"`
		PageIndex      int      `json:"pageIndex"`
		PageSize       int      `json:"pageSize"`
		ProjectSummary *summary `json:"projectSummary,omitempty"`
		Files          []file   `json:"files"`
	}{key, t.Paging.Total, len(files), p, ps, sum, files}, nil
}
